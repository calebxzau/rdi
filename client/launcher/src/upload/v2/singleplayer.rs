use super::stage::Input;
use crate::api::Client;
use crate::tasks::{Context, mods::Batch};
use crate::upload::{
    drafts::Drafts,
    tester::{self, Needs, Proc, Tests},
    testrun::{Line, Target},
};
use anyhow::{Context as _, Result, ensure};
use rdi_modpack::{HEALTHY_FOR, Start, TestResult, WorldHealth};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const SLOT: Target = Target::Join;
const TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
struct Heartbeats {
    health: WorldHealth,
    healthy: Duration,
    crashed: bool,
}

impl Heartbeats {
    fn observe(&mut self, line: &str, marker: &str, elapsed: Duration) {
        if crate::upload::testrun::client_line(line) == Line::Crashed {
            self.crashed = true;
        }
        let Some(value) = line.split_once(marker).map(|(_, tail)| tail.trim()) else {
            return;
        };
        let tick = value.parse::<u64>().ok();
        self.healthy = self.health.observe(elapsed, tick.is_some(), true, tick);
    }
}

pub fn start(
    drafts: Drafts,
    input: Input,
    needs: Needs,
    tests: Tests,
    api: Client,
) -> Result<String> {
    let run = tests.begin(SLOT, "singleplayer".into())?;
    let title = format!("单人世界测试 {}", input.version);
    let key = format!("modpack-test:{}:singleplayer", input.id);
    let tasks = needs.room.install.tasks.clone();
    let runtime = needs.room.install.runtime.clone();
    let worker = tests.clone();
    let task = tasks.submit_steps(
        &runtime,
        title,
        key,
        &["准备隔离实例", "进入单人世界", "确认连续响应"],
        move |ctx| {
            worker.set_task(SLOT, run, ctx.id(), ctx.cancel.clone());
            let result = run_test(&input, &needs, &api, &worker, run, &ctx).and_then(|result| {
                ctx.cancel.check()?;
                drafts.with(&input.id, |draft| {
                    draft.v2.as_mut().context("草稿已切换目标")?.test = Some(result);
                    draft.dirty = true;
                    Ok(())
                })
            });
            if result.is_ok() {
                worker.pass(SLOT, run);
                ctx.finish("单人世界连续正常响应10秒，测试通过");
            }
            worker.end(
                SLOT,
                run,
                None,
                result.as_ref().err().map(|error| format!("{error:#}")),
            );
            result
        },
    );
    tests.set_task(
        SLOT,
        run,
        &task,
        tasks.cancellation(&task).unwrap_or_default(),
    );
    Ok(task)
}

fn run_test(
    input: &Input,
    needs: &Needs,
    api: &Client,
    tests: &Tests,
    run: u64,
    ctx: &Context,
) -> Result<TestResult> {
    let deps = &needs.room.install;
    let cancel = &ctx.cancel;
    ctx.step(0);
    ctx.progress("清理上次测试的隔离实例", None);
    tests.clear_dirs(SLOT);
    tests.set_phase(SLOT, run, "singleplayer_prepare");
    let stage = input.build(deps, ctx)?;
    let draft = stage.draft.as_ref().context("缺少安装清单")?;
    let test_key = draft.test_key()?;
    ctx.report_progress("核对目标版本和发布额度", None);
    let target_check = deps.runtime.block_on(crate::modpack_v2::check_target(
        api,
        &draft.target,
        &draft.version_name,
    ))?;
    ensure!(
        target_check == rdi_modpack::TargetCheck::Available,
        "{}",
        super::CHOOSE_REVISION
    );
    if let Some(pre) =
        super::stage::oversize_request(&input.work, draft, input.metadata.as_ref(), None)?
    {
        let bytes: u64 = pre.files.iter().map(|(_, size)| *size).sum();
        let path = input.work.join("v2-preflight.json");
        ctx.event(format!(
            "覆盖文件共{bytes}字节，超过默认1GiB，正在核对本次发布额度"
        ));
        deps.runtime
            .block_on(crate::modpack_v2::check_allowance(api, &pre))
            .with_context(|| {
                format!(
                    "未确认{bytes}字节的发布额度，暂不启动游戏。请核对{}，获批后重试单人测试",
                    path.display()
                )
            })?;
    }
    let game = tests.new_dir(SLOT, run, || {
        let path = input.work.join(format!("singleplayer-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&stage.game)?;
        std::fs::rename(&stage.game, &path)?;
        Ok(path)
    })?;
    let items = &draft.content.items;
    if !items.is_empty() {
        let batch = Batch::new(items.len());
        batch.phase("校验平台文件");
        let work = crate::modpack_v2::platform_files(api, items, &game, cancel, &batch);
        deps.runtime.block_on(batch.watch_files(ctx, work))?;
    }
    // Platform files may be hard links to dlc. Only replace files in this test instance.
    let stripped = crate::modpack_v2::zstd_jni::prepare_test(&game, cancel, &|line| {
        ctx.report_progress(line, None)
    })?;
    if stripped > 0 {
        ctx.event(format!(
            "已移除{stripped}个测试Mod中重复的zstd-jni，使用RDI运行库"
        ));
    }
    let core = Batch::new(0);
    core.phase("检查RDI核心版本");
    let progress = |p: crate::download::Progress| {
        use crate::packs::human_file_size as size;
        let total = p.total.map(|t| format!("/{}", size(t))).unwrap_or_default();
        core.phase(format!("准备RDI核心 {}{total}", size(p.bytes)));
    };
    let slug = crate::play::core::slug("1.21.1", "neoforge");
    deps.runtime.block_on(core.watch_files(
        ctx,
        crate::play::core::prepare(
            &deps.server,
            &deps.store,
            &game.join("mods"),
            &slug,
            cancel,
            &|| false,
            &|line| core.phase(line),
            &progress,
        ),
    ))?;
    let token = Uuid::now_v7();
    let mut args = Vec::new();
    let mut jvm = vec![format!("-Drdi.modpack.test={token}")];
    if let Start::Bundled { directory } = &draft.start {
        let name = directory.strip_prefix("saves/").context("地图目录无效")?;
        ensure!(
            game.join(directory).join("level.dat").is_file(),
            "必需地图缺失"
        );
        jvm.push(format!("-Drdi.modpack.world={name}"));
        args.extend(["--quickPlaySingleplayer".to_owned(), name.to_owned()]);
    }
    let install = tester::install_deps(&needs.room)?;
    let command = tester::game_command(
        needs,
        &install,
        &game,
        cancel,
        &|line| ctx.report_progress(line, None),
        &jvm,
        "1.21.1",
        "neoforge",
        &args,
        Some(ctx),
    )?;
    tests.check(SLOT, run, cancel)?;
    tests.set_phase(SLOT, run, "singleplayer_loading");
    ctx.step(1);
    ctx.progress("正在自动进入单人世界，等待游戏连续响应10秒", None);
    let started = Instant::now();
    let marker = format!("RDI_V2_TEST {token} ");
    let health = Arc::new(Mutex::new(Heartbeats::default()));
    let output = health.clone();
    let monitor = tests.clone();
    let game_process = crate::mc_launch::spawn_game(&command, &game, move |line| {
        output
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe(&line, &marker, started.elapsed());
        if !line.contains(&marker) {
            monitor.log(SLOT, run, &line);
        }
    })?;
    let proc = Arc::new(Proc::new(game_process.child, false));
    let result = (|| {
        ensure!(tests.attach(SLOT, run, proc.clone()), "测试已取消");
        let mut in_world = false;
        loop {
            tests.check(SLOT, run, cancel)?;
            ensure!(proc.alive(), "游戏已退出，未完成单人测试");
            ensure!(
                started.elapsed() < TIMEOUT,
                "单人世界测试超时，请核对游戏日志及RDI核心版本"
            );
            let (crashed, healthy) = {
                let state = health.lock().unwrap_or_else(|e| e.into_inner());
                (state.crashed, state.healthy)
            };
            ensure!(!crashed, "游戏崩溃，请检查测试日志");
            if healthy > Duration::ZERO {
                if !in_world {
                    tests.set_phase(SLOT, run, "singleplayer_response");
                    ctx.step(2);
                    in_world = true;
                }
                ctx.progress(
                    format!("已连续响应{:.1}秒", healthy.as_secs_f32()),
                    Some(healthy.as_secs_f32() / HEALTHY_FOR.as_secs_f32()),
                );
                if healthy >= HEALTHY_FOR {
                    return Ok(TestResult {
                        test_key,
                        healthy_millis: healthy.as_millis() as u64,
                    });
                }
            } else if in_world {
                ctx.progress("响应中断，等待重新进入世界", Some(0.0));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    })();
    proc.stop()?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_continuously_advancing_world_can_pass() {
        let mut state = Heartbeats::default();
        let marker = "RDI_V2_TEST current ";
        for second in 0..10 {
            state.observe(
                &format!("{marker}{}", second * 20),
                marker,
                Duration::from_secs(second),
            );
        }
        assert!(state.healthy < HEALTHY_FOR);
        state.observe("RDI_V2_TEST previous 200", marker, Duration::from_secs(10));
        assert!(state.healthy < HEALTHY_FOR);
        state.observe("RDI_V2_TEST current reset", marker, Duration::from_secs(10));
        assert_eq!(state.healthy, Duration::ZERO);
        for second in 11..=21 {
            state.observe(
                &format!("{marker}{}", second * 20),
                marker,
                Duration::from_secs(second),
            );
        }
        assert_eq!(state.healthy, HEALTHY_FOR);
        state.observe("RDI_V2_TEST current 440", marker, Duration::from_secs(25));
        assert_eq!(state.healthy, Duration::ZERO);
    }
}

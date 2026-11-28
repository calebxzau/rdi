// J6a: the shipped Windows launcher is a GUI program, so a double-click opens no console.
#![cfg_attr(all(windows, feature = "release-layout"), windows_subsystem = "windows")]
mod anim;
mod api;
mod app;
mod login;
mod account;
mod account_ui;
mod mail;
mod human_time;
mod mail_ui;
mod settings;
mod settings_ui;
mod rdipack2;
mod rdipack2_ui;
mod paths;
mod startup;
mod credentials;
mod msa_sessions;
mod msa_play;
mod hwspec;
mod packs;
mod tasks;
mod plaza;
mod mod_cards;
mod content;
mod rooms;
mod rooms_ui;
mod room_pages_ui;
mod save_import_ui;
mod content_ui;
mod digests;
mod download;
mod download_policy;
mod content_store;
mod catalog;
#[cfg(test)]
mod j4b_tests;
mod import;
mod pack_install;
mod local_packs;
mod pack_options;
mod config;
mod navigation;
mod shell;
mod gallery;
mod wardrobe;
use rdi_renderer::background;
mod gpu_setup;
mod hosts;
mod images;
mod image_cache;
mod avif;
mod java_runtime;
mod mc_install;
mod mc_launch;
mod play;
mod save_import;
mod base_world;
mod base_world_ui;
mod closet;
mod closet_ui;
mod member_figures;
mod crash_watch;
mod route;
#[cfg(test)]
mod test_dir;
mod mcp;
mod upload;
mod mcp_ui;
mod update;
mod update_ui;
use rdi_slint_proto::scene;
mod runtime_probe;
mod window;
mod ui_proof;
use slint::ComponentHandle;
use std::{
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
slint::include_modules!();
#[cfg(feature = "allocation-probe")]
#[global_allocator]
static ALLOCATION_PROBE: rdi_slint_proto::allocation_probe::Counting =
    rdi_slint_proto::allocation_probe::Counting;
fn main() -> std::process::ExitCode {
    // 2026-11-28: the crash watcher (`crash_watch`) runs nothing else.
    if std::env::args().nth(1).as_deref() == Some(crash_watch::WATCH_ARG) {
        return crash_watch::watch(&std::env::args().skip(2).collect::<Vec<_>>());
    }
    // J6c: a staged launcher proves it can create its GPU device before it replaces this one.
    // Nothing else runs: no data folder, lock or log, since it starts from the staging folder.
    if std::env::args().nth(1).as_deref() == Some(update::SELF_CHECK_ARG) {
        return match gpu_setup::self_check() {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error:#}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    match run() {
        Ok(()) => {
            crash_watch::finish(crash_watch::End::Normal);
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            if startup::report_fatal(&error) {
                crash_watch::finish(crash_watch::End::Reported);
            }
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> anyhow::Result<()> {
    let started = Instant::now();
    let config = config::Config::read()?;
    paths::init()?;
    let data = paths::data_dir();
    let instance = startup::lock_instance(&data)?;
    startup::init_logging(&config.log, &data)?;
    crash_watch::start(startup::log_dir(&data).as_deref());
    #[cfg(not(feature = "release-layout"))]
    crash_watch::self_test()?;
    tracing::info!(
        version = env!("RDI_APP_VERSION"),
        data = %data.display(),
        release_layout = cfg!(feature = "release-layout"),
        "Launcher starting"
    );
    if !config.ignored.is_empty() {
        tracing::info!(arguments = ?config.ignored, "Ignoring arguments of the old start.exe");
    }
    // J6c: the release layout updates itself; before the GPU, so a broken UI can be replaced.
    let install = paths::install_dir().filter(|_| update::PLATFORM.is_some()).map(update::Install::new);
    if let Some(launcher) = install.as_ref().and_then(update::at_start) {
        tracing::warn!("Restored the previous launcher; starting it");
        drop(instance);
        update::relaunch(&launcher);
        return Ok(());
    }
    let update_status = match &install {
        Some(install) => match api::server::ServerApi::from_dir(config.server.clone(), &data) {
            Ok(api) => update::start(install.clone(), route::Endpoint::new(&config.server), api.http),
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), "Launcher update not started");
                update::Status::disabled()
            }
        },
        None => update::Status::disabled(),
    };
    let restart = Rc::new(std::cell::Cell::new(false));
    let log_stage = |stage: &str| {
        tracing::info!(
            stage,
            elapsed_ms = started.elapsed().as_millis(),
            "Startup stage"
        );
    };
    let mut selector = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(config.renderer.clone());
    if config.renderer == "femtovg-wgpu" {
        selector = selector.require_wgpu_30(gpu_setup::configuration(config.gpu_setup));
        log_stage("gpu-configured");
    }
    selector.select()?;
    log_stage("backend-selected");
    let ui = AppWindow::new()?;
    // 「RDI 6.8.0」 in every build (owner, 2026-11-28), as the task manager shows it.
    ui.set_window_title(concat!("RDI ", env!("RDI_APP_VERSION")).into());
    log_stage("window-created");
    if let Some(scale) = config.scale {
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
    }
    // 实心窗口 from 设置 applies from the next start, as in Compose.
    if config.solid || settings::solid_window(&settings::config_path()) {
        ui.window().with_winit_window(|w| w.set_transparent(false));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(2)
        .enable_all()
        .build()?;
    let paused = Arc::new(AtomicBool::new(false));
    window::wire(
        &ui,
        paused.clone(),
        config.scene.probe && config.scene.probe_unfocused,
    );
    let proof = if config.ui_proof || config.menu_proof {
        ui.set_ui_proof(config.ui_proof);
        Some(ui_proof::Proof::wire(&ui, runtime.handle().clone(), config.server.clone(), config.ui_proof_script, !config.no_scene, config.menu_proof))
    } else { None };
    // Only the menu screen animates the parade. Other screens cover its strip, so the UI timer
    // drops its textures; the scene itself stays loaded so returning to the menu resumes at once.
    let scene_frozen = Rc::new(std::cell::Cell::new(config.ui_proof && !config.ui_proof_live_scene));
    let render_frozen = scene_frozen.clone();
    let timer_frozen = scene_frozen.clone();
    let render_proof = proof.clone();
    let timer_proof = proof.clone();
    let scene_options = config.scene;
    scene::diagnostics::enable(scene_options.probe);
    let mut last_snapshot = Instant::now();
    let mut scene_live_start = None;
    let no_scene = config.no_scene;
    let scene_enabled = Arc::new(AtomicBool::new(!no_scene));
    let render_enabled = scene_enabled.clone();
    let render_paused = paused.clone();
    let clock = Rc::new(std::cell::RefCell::new(scene::perf::Clock::new()));
    let render_clock = clock.clone();
    let stats = Rc::new(std::cell::RefCell::new(runtime_probe::Stats::default()));
    let render_stats = stats.clone();
    let mut terminal_reported = false;
    let mut scene_loader = None;
    let mut scene_start = None;
    // Shared with the UI timer, which drops the parade's textures while nobody can see them.
    let scene_slot: Rc<std::cell::RefCell<Option<background::Renderer>>> = Rc::default();
    let render_scene = scene_slot.clone();
    let mut scene_bound = false;
    let mut scene_epoch = 0;
    let shell = shell::Shell::new(&ui, config.gallery, runtime.handle().clone());
    let app = app::App::new(&ui, config, runtime.handle().clone(), paused.clone())?;
    let _update_ui = update_ui::wire(&ui, update_status, app.borrow().tasks(), restart.clone());
    log_stage("app-created");
    let confirm_install = install.clone();
    let weak = ui.as_weak();
    let state = Rc::downgrade(&app);
    // U4e2: the skin preview's player, created on first use with the window's device. The room
    // page's members (2026-11-27) share it.
    let mut gpu: Option<(slint::wgpu_30::wgpu::Device, slint::wgpu_30::wgpu::Queue)> = None;
    let mut avatar_renderer: Option<rdi_renderer::avatar::Renderer> = None;
    let mut member_drawer = member_figures::Drawer::new("member", member_figures::FIGURE_WIDTH, member_figures::FIGURE_HEIGHT);
    let mut me_drawer = member_figures::Drawer::new("me", account_ui::FIGURE_WIDTH, account_ui::FIGURE_HEIGHT);
    // The skin preview's turn, walk and drag; a new one each time the preview opens.
    let mut preview_motion: Option<member_figures::Motion> = None;
    let mut failed = false;
    let mut first = true;
    let mut frame_pacing = scene::perf::FramePacing::default();
    ui.window()
        .set_rendering_notifier(move |stage, api| match stage {
            slint::RenderingState::RenderingSetup => {
                if let slint::GraphicsAPI::WGPU30 { device, queue, .. } = api {
                    tracing::info!(
                        stage = "rendering-setup",
                        elapsed_ms = started.elapsed().as_millis(),
                        "Startup stage"
                    );
                    gpu = Some((device.clone(), queue.clone()));
                    scene::diagnostics::snapshot(device, "rendering-setup");
                    if render_enabled.load(Ordering::Relaxed) {
                        let (start, wait) = std::sync::mpsc::sync_channel(1);
                        scene_start = Some(start);
                        match background::spawn(device.clone(), queue.clone(), wait, scene_options) {
                            Ok(loader) => {scene_loader = Some(loader);render_stats.borrow_mut().loading=true;},
                            Err(error) => { tracing::error!(error=%format!("{error:#}"), "Scene worker failed to start"); render_enabled.store(false, Ordering::Relaxed); }
                        }
                    }
                } else {
                    tracing::error!("wgpu is unavailable");
                    failed = true;
                }
            }
            slint::RenderingState::BeforeRendering if !failed => {
                if let Some(proof) = &render_proof { proof.borrow_mut().before_frame(); }
                if let (Some((device, _)), Some(ui), Some(app)) =
                    (gpu.clone(), weak.upgrade(), state.upgrade())
                {
                    let mut scene_slot = render_scene.borrow_mut();
                    if let Some(loader) = &scene_loader {
                        match loader.try_recv() {
                            Ok(Ok(scene)) => { *scene_slot = Some(scene); scene_loader = None; }
                            Ok(Err(error)) => { tracing::error!(error=%format!("{error:#}"), "Scene unavailable; static fallback"); scene_loader = None; render_enabled.store(false, Ordering::Relaxed); }
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => { tracing::error!("Scene worker disconnected; static fallback"); scene_loader = None; render_enabled.store(false, Ordering::Relaxed); }
                            Err(std::sync::mpsc::TryRecvError::Empty) => {}
                        }
                    }
                    if scene_options.drop_after.is_some_and(|seconds| scene_live_start.is_some_and(|t: Instant| t.elapsed().as_secs() >= seconds)) {
                        ui.set_parade(Default::default()); *scene_slot = None; scene_bound = false; scene_live_start = None;
                        render_enabled.store(false, Ordering::Relaxed);
                        tracing::warn!("Diagnostic terminal scene fallback");
                        scene::diagnostics::snapshot(&device, "terminal-drop");
                    }
                    if !render_enabled.load(Ordering::Relaxed) {
                        app.borrow_mut().stop_player_appearance();
                        scene_loader=None;scene_start=None;
                    }
                    let epoch = render_clock.borrow().generation();
                    if epoch != scene_epoch {
                        if let Some(scene) = scene_slot.as_mut() { scene.pause(); }
                        scene_epoch = epoch;
                    }
                    // Textures the UI timer released come back with one frame once the strip shows
                    // again, also on a screen that holds the parade (the login screen).
                    let rebind = scene_bound
                        && scene_slot.as_ref().is_some_and(|scene| !scene.has_targets())
                        && !parade_unseen(&ui, render_frozen.get());
                    let hold = !rebind && (render_paused.load(Ordering::Relaxed) || ui_proof::scene_held(render_frozen.get(), scene_bound));
                    if hold && let Some(scene) = scene_slot.as_mut() { scene.pause(); }
                    if !hold && let Some(scene) = scene_slot.as_mut() {
                        let appearance=app.borrow_mut().take_player_appearance();
                        let online_players=app.borrow_mut().take_online_players();
                        let crowd_skins=app.borrow_mut().take_crowd_skins();
                        // Pages other than the home menu cover the bottom edge; the players walk out of sight.
                        scene.set_hidden(!ui.get_parade_visible());
                        let size = ui.window().size();
                        let scale = ui.window().scale_factor();
                        // The strip along the bottom edge only; Slint paints the rest of the window.
                        let strip = (ui.get_parade_height() * scale).round() as u32;
                        let result=(|| {
                            if let Some(appearance)=appearance { scene.set_player_appearance(appearance)?; }
                            if let Some(ids)=online_players { scene.set_online_players(ids); }
                            for (id,skin) in crowd_skins { scene.set_crowd_skin(&id,skin)?; }
                            scene.render(render_clock.borrow().elapsed(), size.width, strip, scale)
                        })();
                        match result {
                            Ok((rendered, resized)) => {
                                if rendered {render_stats.borrow_mut().scene_frames+=1;}
                                // A frame still in flight delays it; nothing else may ask for one.
                                if rebind && !rendered { ui.window().request_redraw(); }
                                if rendered && (!scene_bound || resized) {
                                    match slint::Image::try_from(scene.output().clone()) {
                                        Ok(image) => ui.set_parade(image),
                                        Err(error) => tracing::error!(error=%error, "Parade texture cannot be shown"),
                                    }
                                    if !scene_bound {
                                        scene_live_start = Some(Instant::now());
                                        tracing::info!(elapsed_ms=started.elapsed().as_millis(), "First live scene frame");
                                    }
                                    scene_bound = true;
                                }
                            }
                            Err(error) => {
                                tracing::error!(error=%format!("{error:#}"), "Scene stopped; terminal static fallback");
                                ui.set_parade(Default::default()); *scene_slot = None; scene_bound = false;
                                render_enabled.store(false, Ordering::Relaxed);
                            }
                        }
                    }
                    drop(scene_slot);
                    if !render_enabled.load(Ordering::Relaxed) {
                        app.borrow_mut().stop_player_appearance();
                        scene_loader=None;scene_start=None;
                        if !terminal_reported && !no_scene {
                            tracing::warn!("Terminal scene state; resources detached and no reload permitted");
                            terminal_reported=true;
                        }
                    }
                    {let mut stats=render_stats.borrow_mut();stats.bound=scene_bound;stats.loading=scene_loader.is_some();}
                    let make_avatar = || -> anyhow::Result<rdi_renderer::avatar::Renderer> {
                        let (device, queue) = gpu.clone().ok_or_else(|| anyhow::anyhow!("wgpu is unavailable"))?;
                        let renderer = rdi_renderer::avatar::Renderer::new(device, queue)?;
                        tracing::info!("皮肤预览渲染器已创建");
                        Ok(renderer)
                    };
                    {
                        const PREVIEW: &str = "preview";
                        let avatar = app.borrow().avatar();
                        let mut slot = avatar.borrow_mut();
                        if slot.clear {
                            if let Some(a) = &mut avatar_renderer { a.remove_figure(PREVIEW); }
                            slot.clear = false;
                        }
                        if !slot.active || slot.failed {
                            preview_motion = None;
                        }
                        if slot.active && !slot.failed {
                            let closet = ui.global::<Closet>();
                            let scale = ui.window().scale_factor();
                            let drag = closet.get_avatar_dragged().then(|| (closet.get_avatar_drag_x() * scale, closet.get_avatar_drag_y() * scale));
                            let motion = preview_motion.get_or_insert_with(member_figures::Motion::front);
                            let pose = motion.advance(true, drag, Instant::now());
                            let result = (|| -> anyhow::Result<Option<slint::Image>> {
                                let a = member_figures::renderer(&mut avatar_renderer, make_avatar)?;
                                if let Some(appearance) = slot.pending.take() { a.set_figure(PREVIEW, &appearance)?; }
                                let Some(pose) = pose else { return Ok(None) };
                                a.render(PREVIEW, pose, 600, 900)?
                                    .map(|texture| slint::Image::try_from(texture).map_err(|e| anyhow::anyhow!("预览纹理无法交给Slint：{e}")))
                                    .transpose()
                            })();
                            match result {
                                Ok(Some(image)) => {
                                    let closet = ui.global::<Closet>();
                                    closet.set_avatar(image);
                                    if closet.get_avatar_state() == 0 {
                                        tracing::info!("皮肤预览首帧已绘制");
                                        closet.set_avatar_state(1);
                                    }
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    tracing::error!(error = %format!("{error:#}"), "皮肤预览绘制失败；改用静态预览图");
                                    slot.failed = true;
                                    avatar_renderer = None;
                                    member_drawer.reset();
                                    me_drawer.reset();
                                }
                            }
                        }
                    }
                    {
                        let scale = ui.window().scale_factor();
                        let figures = app.borrow().member_figures();
                        let mut slot = figures.borrow_mut();
                        let pointer = member_figures::rooms_pointer(&ui);
                        match member_drawer.draw(&mut slot, scale, &pointer, &mut avatar_renderer, &make_avatar) {
                            Ok(frames) => member_figures::show_members(&ui, frames),
                            Err(error) => {
                                tracing::error!(error = %format!("{error:#}"), "成员3D形象绘制失败；改用头像");
                                slot.failed = true;
                                slot.busy = false;
                            }
                        }
                        drop(slot);
                        // 2026-11-28: 个人信息 shows the account's own figure.
                        let figures = app.borrow().me_figure();
                        let mut slot = figures.borrow_mut();
                        let pointer = account_ui::pointer(&ui);
                        match me_drawer.draw(&mut slot, scale, &pointer, &mut avatar_renderer, &make_avatar) {
                            Ok(frames) => account_ui::show_figure(&ui, frames),
                            Err(error) => {
                                tracing::error!(error = %format!("{error:#}"), "个人信息3D形象绘制失败；改用头像");
                                slot.failed = true;
                                slot.busy = false;
                            }
                        }
                    }
                    if let Some(proof) = &render_proof { proof.borrow_mut().underlay_done(); }
                    if scene_options.probe && last_snapshot.elapsed().as_secs() >= 5 {
                        device.poll(slint::wgpu_30::wgpu::PollType::Poll).ok();
                        scene::diagnostics::snapshot(&device, if scene_bound {"app-live"} else {"app-static"});
                        last_snapshot = Instant::now();
                    }
                }
            }
            slint::RenderingState::BeforeRendering => {
                if let Some(proof) = &render_proof { proof.borrow_mut().before_frame(); }
            }
            slint::RenderingState::AfterRendering => {
                if let Some(proof) = &render_proof { proof.borrow_mut().after_frame(scene_bound); }
                render_stats.borrow_mut().ui_frames+=1;
                if scene_options.frame_stats {
                    if render_paused.load(Ordering::Relaxed) || ui_proof::scene_held(render_frozen.get(), scene_bound) {
                        frame_pacing.reset();
                    } else if let Some(s) = frame_pacing.frame(Instant::now()) {
                        tracing::info!(count=s.count, p50_ms=s.p50_ms, p95_ms=s.p95_ms, p99_ms=s.p99_ms, max_ms=s.max_ms, over_25ms=s.over_25ms, over_30ms=s.over_30ms, "Frame pacing");
                    }
                }
                if let Some(start) = scene_start.take() && start.send(()).is_err() {
                    tracing::error!("Scene worker disconnected before initialization");
                    render_enabled.store(false, Ordering::Relaxed);
                }
                if first {
                    tracing::info!(
                        elapsed_ms = started.elapsed().as_millis(),
                        scale = weak.upgrade().map(|u| u.window().scale_factor()),
                        "First frame"
                    );
                    first = false;
                    // J6c: this launcher opened its window, so the update that brought it stays.
                    if let Some(install) = &confirm_install {
                        update::pending::confirm(install);
                    }
                }
            }
            slint::RenderingState::RenderingTeardown => {
                avatar_renderer = None;
                member_drawer.reset();
                me_drawer.reset();
                gpu = None;
                render_scene.borrow_mut().take();
                scene_loader = None;
                scene_start = None;
                render_enabled.store(false, Ordering::Relaxed);
            }
            _ => {}
        })
        .or_else(|e| match e {
            // The software renderer is only used for memory comparison; it runs without the parade.
            slint::SetRenderingNotifierError::Unsupported => {
                tracing::warn!("Renderer has no rendering notifier; the parade is disabled");
                scene_enabled.store(false, Ordering::Relaxed);
                Ok(())
            }
            e => Err(anyhow::anyhow!("rendering notifier: {e:?}")),
        })?;
    let timer = slint::Timer::default();
    let state = Rc::downgrade(&app);
    let mut last = Instant::now();
    let timer_ui = ui.as_weak();
    let mut last_probe_redraw = Instant::now();
    let mut control = runtime_probe::Control::new();
    let scene_active = {
        let (enabled, paused, frozen, stats) = (scene_enabled.clone(), paused.clone(), timer_frozen.clone(), stats.clone());
        Rc::new(move || {
            enabled.load(Ordering::Relaxed) && !paused.load(Ordering::Relaxed)
                && !ui_proof::scene_held(frozen.get(), stats.borrow().bound)
        })
    };
    // Scene frames get their own short timer, which only runs while the scene animates.
    // The 16ms timer below keeps driving UI logic, so a paused or background window stays idle.
    let pacer = Rc::new(slint::Timer::default());
    {
        let (active, clock, ui) = (scene_active.clone(), clock.clone(), ui.as_weak());
        pacer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(scene_options.pacer_ms),
            move || {
                if clock.borrow_mut().tick(Instant::now(), active())
                    && let Some(ui) = ui.upgrade()
                {
                    // Set here, not while rendering, so it cannot schedule a second frame.
                    ui.set_parade_revision(ui.get_parade_revision().wrapping_add(1) & i32::MAX);
                    ui.window().request_redraw();
                }
            },
        );
        pacer.stop();
    }
    let timer_pacer = pacer.clone();
    let timer_scene = scene_slot;
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(16),
        move || {
            let now = Instant::now();
            let dt = now.duration_since(last).as_secs_f32();
            last = now;
            if let Some(ui) = timer_ui.upgrade() {
                let mut shell = shell.borrow_mut();
                shell.tick();
                // Proof-only diagnostics retain their own freeze override. Production follows navigation/game state.
                if !ui.get_ui_proof() { timer_frozen.set(shell.scene_frozen(&ui)); }
                // Unseen, the parade's textures go; its next frame creates them again.
                if parade_unseen(&ui, timer_frozen.get())
                    && !ui.get_ui_proof()
                    && let Ok(mut scene) = timer_scene.try_borrow_mut()
                    && scene.as_mut().is_some_and(|scene| scene.release_targets())
                {
                    ui.set_parade(Default::default());
                    tracing::info!(game = ui.get_game_running(), minimized = ui.window().is_minimized(), "Parade textures released");
                }
            }
            let active = scene_active();
            if active && !timer_pacer.running() {
                timer_pacer.restart();
            } else if !active {
                timer_pacer.stop();
                clock.borrow_mut().tick(now, false);
            }
            if scene_options.probe && last_probe_redraw.elapsed().as_secs() >= 1 {
                if let Some(ui) = timer_ui.upgrade() {
                    control.poll(&ui, &timer_frozen);
                    if let Some(proof) = &timer_proof { proof.borrow().heartbeat(); }
                    runtime_probe::heartbeat(
                        &ui,
                        &stats.borrow(),
                        clock.borrow().elapsed(),
                        active,
                        scene_enabled.load(Ordering::Relaxed),
                    );
                    ui.window().request_redraw();
                }
                last_probe_redraw = now;
            }
            if let Some(proof) = &timer_proof { proof.borrow_mut().tick(stats.borrow().bound); }
            if let Some(app) = state.upgrade() {
                app.borrow_mut().tick(dt);
            }
        },
    );
    ui.run()?;
    pacer.stop();
    timer.stop();
    app.borrow().shutdown_tasks();
    drop(app);
    runtime.shutdown_timeout(Duration::from_secs(2));
    if restart.get()
        && let Some(install) = &install
    {
        tracing::info!("Restarting the updated launcher");
        drop(instance);
        update::relaunch(&install.root.join("start.exe"));
    }
    Ok(())
}
use slint::winit_030::WinitWindowAccessor;

/// Nobody sees the parade while a game runs, the window is minimized or a page covers its strip
/// (`frozen` off the home menu). The UI timer then releases its textures and frames do not recreate them.
fn parade_unseen(ui: &AppWindow, frozen: bool) -> bool {
    ui.get_game_running() || ui.window().is_minimized() || (frozen && !ui.get_parade_visible())
}

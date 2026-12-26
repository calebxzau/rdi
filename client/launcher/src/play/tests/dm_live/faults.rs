use super::*;
use rdi_dm::client::{
    cache::SessionState,
    session::{self, Choice},
};

/// Only change the Core and owner of the DM connection between processes.
pub(super) async fn rollback(root: &Path, mut game: Instance, host: Uuid) -> Result<()> {
    let paths = CachePaths::new(&game.cwd, &game.origin, game.account_id, host)?;
    let account = game.account()?;
    let mut identity = Identity::new(account.server(), &account.uid()?)?;
    identity.origin.clone_from(&game.origin);
    let base = {
        let pool = WorldPool::open(paths.clone(), || false)?;
        let meta = pool.read_session_meta()?.context("missing Rust save")?;
        ensure!(meta.state == SessionState::Clean && meta.pending_upload.is_none());
        ensure!(
            pool.current(true)?
                .context("missing Rust cache")?
                .version()?
                == meta.last_confirmed
        );
        fs::copy(
            paths.hosting().join("session-meta.json"),
            root.join("rust-final.json"),
        )?;
        meta.last_confirmed
    };
    registration::offline(identity.clone(), host, base).await?;
    let folders = game
        .args
        .iter_mut()
        .find(|arg| arg.starts_with("-Dfml.modFolders="))
        .context("missing test mod folders")?;
    *folders = format!(
        "-Dfml.modFolders=rdi%%{};rdi%%{}",
        root.join("rollback-core").display(),
        root.join("classes").display()
    );
    let games = Sessions::default();
    games.set_journal(root.join("running_games.json"));
    let outcome = async {
        let id = game.start(&games, "rollback", Some(host)).await?;
        let link = game
            .wait(&games, &id, "legacy hosting", |state, dm| {
                state["state"] == "singleplayer" && dm["state"] == "Connected"
            })
            .await?;
        let status = query(&games, &id, &link).await?;
        check_writer(&status, false)?;
        ensure!(status["hostId"] == host.to_string() && status["hosting"] == true);
        games.begin_close();
        exited(&games, &id, "rollback").await?;
        let progress = link
            .events()
            .borrow()
            .progress
            .clone()
            .context("missing legacy shutdown")?;
        ensure!(progress["sync"] == "confirmed", "{progress}");
        let version = {
            let pool = WorldPool::open(paths, || false)?;
            let version = pool
                .current(true)?
                .context("missing legacy cache")?
                .version()?;
            ensure!(version.sequence > base.sequence);
            if let Some(meta) = pool.read_session_meta()? {
                ensure!(meta.state == SessionState::Clean && meta.pending_upload.is_none());
                ensure!(version == meta.last_confirmed);
            } else {
                ensure!(!pool.paths().hosting().exists(), "partial legacy cleanup");
            }
            version
        };
        registration::offline(identity, host, version).await?;
        fs::write(
            root.join("legacy-final.json"),
            serde_json::to_vec(&version)?,
        )?;
        println!("rollback Rust {base:?} -> Kotlin {version:?}");
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if outcome.is_err() {
        games.stop_all(true);
    }
    for view in games.views() {
        fs::write(root.join("rollback.log"), games.lines(&view.id).join("\n"))?;
    }
    outcome
}

pub(super) async fn exercise(
    root: &Path,
    games: &Sessions,
    host: &Instance,
    id: &str,
    host_id: Uuid,
    link: &ipc::Session,
    case: &str,
) -> Result<()> {
    let before = query(games, id, link).await?;
    match case {
        "rust-fault-restart" => {
            fs::write(root.join("restart-gateway"), [])?;
            let after = timeout(Duration::from_secs(90), async {
                loop {
                    ensure!(
                        games.session_alive(id),
                        "game exited during gateway restart"
                    );
                    let state = query(games, id, link).await?;
                    if root.join("gateway-restarted").exists()
                        && state["state"] == "Connected"
                        && !state["sessionId"].is_null()
                        && state["sessionId"] != before["sessionId"]
                    {
                        return Ok::<_, anyhow::Error>(state);
                    }
                    sleep(Duration::from_millis(300)).await;
                }
            })
            .await
            .context("host did not re-register")??;
            ensure!(
                after["dmSessionId"] == before["dmSessionId"]
                    && after["hostId"] == before["hostId"]
            );
            ensure!(after["confirmed"] == before["confirmed"]);
            println!(
                "gateway re-registered {} -> {} at {}",
                before["sessionId"], after["sessionId"], after["confirmed"]
            );
            // Allow the newly-bound game to finish its initial sync chunk request.
            sleep(Duration::from_secs(2)).await;
        }
        "rust-fault-wait" => {
            games.begin_close();
            timeout(Duration::from_secs(25), async {
                while !games.prompt().is_some_and(|(key, _)| key == id) {
                    sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .context("missing overdue save prompt")?;
            ensure!(games.reserve_pack_removal("host").is_err());
            games.wait_longer(id);
            ensure!(games.prompt().is_none());
            println!("continued waiting for the local save");
        }
        "rust-fault-timeout" => {
            fs::write(host.cwd.join("stall-final-upload"), [])?;
            games.begin_close();
            exited(games, id, "host").await?;
            ensure!(!games.with(|inner| {
                inner
                    .list
                    .iter()
                    .find(|g| g.id == id)
                    .unwrap()
                    .lifecycle
                    .restart_safe()
            }));
            let paths = CachePaths::new(&host.cwd, &host.origin, host.account_id, host_id)?;
            let pool = WorldPool::open(paths, || false)?;
            let meta = pool
                .read_session_meta()?
                .context("missing interrupted host")?;
            ensure!(meta.state == SessionState::FinalUploadTimedOut);
            ensure!(serde_json::to_value(meta.last_confirmed)? == before["confirmed"]);
            let choice = session::inspect(&pool, meta.last_confirmed)?.choice();
            ensure!(
                choice == Choice::CompleteUpload,
                "unexpected recovery {choice:?}"
            );
            let pending = meta.pending_upload.context("missing pending packet")?;
            ensure!(
                pending.final_upload && pending.target.sequence == meta.last_confirmed.sequence + 1
            );
            println!(
                "timeout preserved {:?}, recoverable {:?} {choice:?}",
                meta.last_confirmed, pending.target
            );
            if env::var_os("RDI_DM_LIVE_RECOVERY").is_some() {
                drop(pool);
                fs::remove_file(host.cwd.join("stall-final-upload"))?;
                recover(root, host, host_id, meta.last_confirmed).await?;
            }
        }
        _ => anyhow::bail!("unknown fault case"),
    }
    Ok(())
}

/// Reopen the original game directory, choose through Minecraft's own screen,
/// then verify the clean shutdown against both the local pool and the server.
pub(super) async fn recover(
    root: &Path,
    game: &Instance,
    host: Uuid,
    base: rdi_dm::wire::Version,
) -> Result<()> {
    let action = env::var("RDI_DM_LIVE_RECOVERY")?;
    ensure!(matches!(
        action.as_str(),
        "upload" | "cloud" | "local" | "preserve"
    ));
    let account = game.account()?;
    let mut identity = Identity::new(account.server(), &account.uid()?)?;
    identity.origin.clone_from(&game.origin);
    registration::offline(identity.clone(), host, base).await?;
    let paths = CachePaths::new(&game.cwd, &game.origin, game.account_id, host)?;
    let meta = paths.hosting().join("session-meta.json");
    if action == "preserve" {
        // Simulate an interrupted directory install, keeping the original
        // metadata outside the world so the game must offer PreserveLocal.
        fs::rename(&meta, root.join("interrupted.json"))?;
    } else {
        fs::copy(&meta, root.join("interrupted.json"))?;
    }
    let original_level = fs::read(paths.hosting().join("world/level.dat"))?;
    fs::write(game.cwd.join("recovery-action"), &action)?;
    let games = Sessions::default();
    games.set_journal(root.join("running_games.json"));
    let result = async {
        let id = game.start(&games, "recovery", Some(host)).await?;
        if let Ok(reason) = env::var("RDI_DM_LIVE_RECOVERY_FAULT") {
            ensure!(matches!(reason.as_str(), "lease" | "version"));
            game.wait(&games, &id, "recovery refused", |_, dm| {
                dm["state"] == "Failed"
                    && dm["hosting"] == false
                    && dm["failure"].is_string()
                    && root.join("recovery-fault").is_file()
                    && game.cwd.join("recovery-selected").is_file()
            })
            .await?;
            games.stop(&id, false)?;
            exited(&games, &id, "recovery").await?;
            ensure!(fs::read(&meta)? == fs::read(root.join("interrupted.json"))?);
            ensure!(fs::read(paths.hosting().join("world/level.dat"))? == original_level);
            registration::offline(identity, host, base).await?;
            println!("recovery blocked after {reason} change, original save preserved");
            return Ok(());
        }
        let link = game
            .wait(&games, &id, "reopened", |state, dm| {
                state["state"] == "singleplayer"
                    && dm["state"] == "Connected"
                    && game.cwd.join("recovery-selected").is_file()
            })
            .await?;
        let selected = fs::read_to_string(game.cwd.join("recovery-selected"))?;
        ensure!(selected.split_whitespace().next() == Some(action.as_str()));
        let status = query(&games, &id, &link).await?;
        ensure!(status["hostId"] == host.to_string() && status["hosting"] == true);
        check_writer(&status, true)?;
        games.begin_close();
        exited(&games, &id, "recovery").await?;
        let progress = link
            .events()
            .borrow()
            .progress
            .clone()
            .context("missing recovery exit")?;
        ensure!(progress["sync"] == "confirmed", "{progress}");
        let version = {
            let pool = WorldPool::open(paths, || false)?;
            let meta = pool
                .read_session_meta()?
                .context("missing recovered session")?;
            ensure!(meta.state == SessionState::Clean && meta.pending_upload.is_none());
            let version = pool
                .current(true)?
                .context("missing recovered checkpoint")?
                .version()?;
            ensure!(version == meta.last_confirmed && version.sequence > base.sequence);
            version
        };
        registration::offline(identity, host, version).await?;
        if action == "preserve" {
            let mut saved = false;
            for entry in fs::read_dir(game.cwd.join("rdi/dm/rescue"))? {
                let entry = entry?;
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{host}-"))
                    && fs::read(entry.path().join("world/level.dat"))? == original_level
                {
                    saved = true;
                }
            }
            ensure!(saved, "original local world missing after recovery");
        }
        println!("recovered {selected} and saved {version:?}");
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if result.is_err() {
        games.stop_all(true);
    }
    for view in games.views() {
        fs::write(root.join("recovery.log"), games.lines(&view.id).join("\n"))?;
    }
    result
}

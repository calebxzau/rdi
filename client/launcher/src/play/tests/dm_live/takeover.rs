//! Local takeover probes. Only the isolated restore skips hosting the opened world.
use super::*;
use crate::dm::election::{self, Election};
use rdi_dm::{
    client::{
        layout::WorldLayout,
        session::{self, Choice},
        takeover::{Candidate, Decision, Lease},
    },
    wire::Version,
};
use std::sync::mpsc;

/// Enter the same room from the title screen without a new launch or IPC connection.
pub(super) async fn rejoin(
    game: &Instance,
    games: &Sessions,
    id: &str,
    link: &ipc::Session,
    host: Uuid,
    first: &Value,
) -> Result<()> {
    let account = game.account()?;
    let mut identity = Identity::new(account.server())?;
    identity.origin.clone_from(&game.origin);
    if game.origin.starts_with("https://") {
        crate::dm::launch::bind_loopback_tls(&mut identity, &game.cwd)?;
    }
    let paths = CachePaths::new(&game.cwd, &game.origin, game.account_id, host)?;
    let meta = WorldPool::open(paths, || false)?
        .read_session_meta()?
        .context("missing title checkpoint")?;
    ensure!(meta.pending_upload.is_none());
    registration::offline(identity, host, meta.last_confirmed).await?;
    if public_takeover() {
        ensure!(!account.dm_host(host).await?.is_public);
        account.dm_set_public(host, true).await?;
    }
    fs::write(game.cwd.join("manual-rejoin"), host.to_string())?;
    game.wait(games, id, "manual takeover", |state, dm| {
        state["state"] == "singleplayer" && dm["state"] == "Connected" && dm["hosting"] == true
    })
    .await?;
    let current = query(games, id, link).await?;
    check_writer(&current, true)?;
    ensure!(current["hostId"] == host.to_string());
    ensure!(current["dmSessionId"].is_string() && current["dmSessionId"] != first["dmSessionId"]);
    ensure!(
        current["confirmed"]["sequence"].as_u64().unwrap_or(0)
            >= u64::from(meta.last_confirmed.sequence)
    );
    ensure!(game.cwd.join("takeover-pressed").is_file());
    Ok(())
}

fn claim(identity: Identity, host: Uuid) -> Result<(Lease, Election, Version)> {
    let candidate = Candidate::new(host, true)?;
    let mut http = Election::new(identity, host)?;
    let version = http.offline_version(&|| Ok(()))?;
    for _ in 0..5 {
        match candidate.claim(&mut http, None, &|| Ok(()))? {
            Decision::Granted(lease) => return Ok((lease, http, version)),
            Decision::Pending(wait) => std::thread::sleep(wait),
            other => anyhow::bail!("unexpected election result {other:?}"),
        }
    }
    anyhow::bail!("local election did not finish")
}

fn install(
    identity: Identity,
    host: Uuid,
    candidate: Uuid,
    dir: PathBuf,
    version: Version,
    stop: Cancellation,
) -> Result<()> {
    let mut http = Election::new(identity.clone(), host)?;
    let paths = CachePaths::new(&dir, &identity.origin, identity.account_id, host)?;
    let actual = election::download(identity, &dir, host, candidate, stop.clone())?;
    ensure!(actual == version, "version changed during takeover");
    let cancelled = stop.clone();
    let pool = WorldPool::open(paths, move || cancelled.cancelled())?;
    let mut refresh = || http.offline_version(&|| stop.check());
    let recovery = session::inspect(&pool, refresh()?)?;
    ensure!(
        recovery.choice() == Choice::Current,
        "unexpected local data, preserving it"
    );
    let plan = recovery.confirm(&pool, refresh()?, session::Decision::UseHost)?;
    let world = plan.install(WorldLayout::Anvil1211, &mut refresh)?;
    ensure!(world == pool.paths().hosting().join("world") && world.join("level.dat").is_file());
    ensure!(version == refresh()?);
    println!("takeover installed {}", serde_json::to_value(version)?);
    Ok(())
}

pub(super) async fn open(root: &Path, games: &Sessions, host: Uuid) -> Result<()> {
    let mut next = Instance::load(root, "takeover")?;
    let guest: Instance = serde_json::from_slice(&fs::read(root.join("guest.json"))?)?;
    ensure!(guest.account_id == next.account_id && guest.origin == next.origin);
    ensure!(guest.cwd.canonicalize()? != next.cwd.canonicalize()?);
    let account = next.account()?;
    let mut identity = Identity::new(account.server())?;
    identity.origin.clone_from(&next.origin);
    let elector = identity.clone();
    let (mut lease, mut http, version) =
        tokio::task::spawn_blocking(move || claim(elector, host)).await??;
    let candidate = lease.candidate_id();
    let (release, done) = mpsc::channel::<()>();
    let stop = Cancellation::default();
    let lost = stop.clone();
    let renew = tokio::task::spawn_blocking(move || {
        let mut count = 0;
        while let Err(mpsc::RecvTimeoutError::Timeout) = done.recv_timeout(lease.renew_in()) {
            if let Err(error) = lease.renew(&mut http, &|| Ok(())) {
                lost.cancel();
                let _ = lease.release(&mut http);
                return Err(error);
            }
            count += 1;
        }
        lease.release(&mut http)?;
        ensure!(
            version == http.offline_version(&|| Ok(()))?,
            "probe unexpectedly changed the world"
        );
        Ok(count)
    });
    let outcome = async {
        let dir = next.cwd.clone();
        let cancel = stop.clone();
        tokio::task::spawn_blocking(move || {
            install(identity, host, candidate, dir, version, cancel)
        })
        .await??;
        stop.check()?;
        next.args.insert(0, format!("-Drdi.probe.host={host}"));
        let id = next.start(games, "takeover", None).await?;
        next.wait(games, &id, "restored", |s, dm| {
            s["state"] == "singleplayer"
                && s["hosting"] == false
                && dm["hosting"] == false
                && next.cwd.join("saved-marker").exists()
        })
        .await?;
        stop.check()?;
        ensure!(!next.cwd.join("published").exists());
        println!(
            "restored {}",
            fs::read_to_string(next.cwd.join("saved-marker"))?
        );
        games.stop(&id, false)?;
        exited(games, &id, "takeover").await?;
        ensure!(
            games
                .views()
                .iter()
                .any(|v| v.id == id && v.exit_message.as_deref() == Some("已退出"))
        );
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if outcome.is_err() {
        games.stop_all(true);
    }
    drop(release);
    let count = renew.await??;
    outcome?;
    println!("claim released after {count} renewals");
    ensure!(count > 0, "test ended before the first lease renewal");
    Ok(())
}

/// Reopen the interrupted instance with its original account and let Minecraft's
/// recovery screen handle ESC. A fresh session set represents a manual relaunch.
pub(super) async fn cancel(root: &Path, game: &Instance, host: Uuid, base: Version) -> Result<()> {
    let account = game.account()?;
    let mut identity = Identity::new(account.server())?;
    identity.origin.clone_from(&game.origin);
    registration::offline(identity.clone(), host, base).await?;
    let paths = CachePaths::new(&game.cwd, &game.origin, game.account_id, host)?;
    let meta = paths.hosting().join("session-meta.json");
    let level = paths.hosting().join("world/level.dat");
    let before = (fs::read(&meta)?, fs::read(&level)?);
    let games = Sessions::default();
    games.set_journal(root.join("running_games.json"));
    let result = async {
        let id = game.start(&games, "recovery", Some(host)).await?;
        game.wait(&games, &id, "cancelled recovery", |state, dm| {
            state["state"] == "title"
                && dm["dmSessionId"].is_null()
                && game.cwd.join("esc").exists()
        })
        .await?;
        games.stop(&id, false)?;
        exited(&games, &id, "recovery").await?;
        registration::offline(identity, host, base).await?;
        ensure!(
            (fs::read(meta)?, fs::read(level)?) == before,
            "ESC changed the local save"
        );
        println!("cancelled {}", fs::read_to_string(game.cwd.join("esc"))?);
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

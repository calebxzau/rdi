//! Test only. The visitor process has exited. Use a fresh game directory, a
//! manual claim and the same player account. Never register the restored world.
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
    let mut identity = Identity::new(account.server(), &account.uid()?)?;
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

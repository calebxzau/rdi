//! Rebuild a closed game's frozen batches against a new, empty master. Only
//! Rust writes here. The original host never connects to this test service.
use super::{Instance, checkpoint, registration, takeover};
use crate::{
    dm::{election::Election, identity::Identity, remote::Http},
    play::Sessions,
};
use anyhow::{Context, Result, bail, ensure};
use rdi_dm::{
    client::{
        builder::{Input, Sealed},
        cache::WorldPool,
        create::Creation,
        layout::WorldLayout,
        remote::{self, Session},
        session::{self, Choice},
        submit,
    },
    wire::{Envelope, Manifest},
};
use serde_json::Value;
use std::{env, fs, path::Path};
use tokio::runtime::Handle;
use uuid::Uuid;

#[path = "../../../../../../common/dm-rs/tests/support/live_batches.rs"]
mod batches;
use batches::{Operation, header, operations, replay_batches};

fn create(game: &Path, identity: &Identity, op: &Operation) -> Result<WorldPool> {
    let Envelope::Initial { meta, manifest } = header(op)? else {
        bail!("missing DMIN");
    };
    let seal = fs::read(op.path.join("seal.json"))?;
    let sealed = replay_batches(op, game, None, Input::Initial { meta }, &seal)?;
    ensure!(sealed.target().records == manifest.records);
    let account = identity.account_id;
    let origin = &identity.origin;
    let mut http = Http::new(identity.clone(), origin, None)?;
    let send = |creation: &Creation, http: &mut Http| -> Result<_> {
        let mut body = creation.open_body()?;
        let len = body.metadata()?.len();
        Ok(remote::create(http, account, &mut body, len, &|| Ok(()))?)
    };
    // Discard the first successful result and reopen the persistent request.
    let pending = Creation::stage(game, origin, account, &sealed, || false)?;
    let first = send(&pending, &mut http)?;
    let request = pending.request_id();
    drop(pending);
    let mut creation = Creation::resume(game, origin, account, request, || false)?;
    let receipt = send(&creation, &mut http)?;
    ensure!(receipt == first && receipt.version.sequence == 1);
    creation.accept(receipt)?;
    let mut election = Election::new(identity.clone(), receipt.host)?;
    let mut refresh = || election.owner_version(&|| Ok(()));
    let pool = WorldPool::open(creation.paths(game)?, || false)?;
    let current = creation.publish(&pool, refresh()?, true)?;
    ensure!(current.version()? == receipt.version && current.records == manifest.records);
    let recovery = session::inspect(&pool, refresh()?)?;
    ensure!(recovery.choice() == Choice::Current);
    let plan = recovery.confirm(&pool, refresh()?, session::Decision::UseHost)?;
    let world = plan.install(WorldLayout::Anvil1211, &mut refresh)?;
    ensure!(world == pool.paths().hosting().join("world") && world.join("level.dat").is_file());
    println!(
        "single host {} after two requests for {request}",
        receipt.host
    );
    Ok(pool)
}

fn rebuild(pool: &WorldPool, session: Session, op: &Operation) -> Result<Sealed> {
    let Envelope::Upload(mut info, delta) = header(op)? else {
        bail!("missing DMUP");
    };
    ensure!(info.player == session.account);
    let recorded = Manifest::decode(&fs::read(op.path.join("base.dmmf"))?)?;
    let expected = delta.apply(&recorded)?;
    let base = pool.current(true)?.context("missing local base")?;
    ensure!(base.records == recorded.records && base.sequence == recorded.sequence);
    // New host, cycle and gateway session. Never edit the original capture.
    let mut seal: Value = serde_json::from_slice(&fs::read(op.path.join("seal.json"))?)?;
    ensure!(seal["expectedBase"] == serde_json::to_value(recorded.version()?)?);
    seal["expectedBase"] = serde_json::to_value(base.version()?)?;
    info.session = session.session;
    let input = Input::Upload {
        base: &base,
        source: pool.store(),
        info,
    };
    let sealed = replay_batches(
        op,
        pool.paths().dm(),
        Some(&base),
        input,
        &serde_json::to_vec(&seal)?,
    )?;
    ensure!(sealed.target().sequence == op.sequence && sealed.target().records == expected.records);
    Ok(sealed)
}

fn write(game: &Path, identity: Identity) -> Result<Uuid> {
    let directory = env::var_os("RDI_DM_REPLAY_BATCHES").context("missing takeover capture")?;
    let ops = operations(Path::new(&directory))?;
    let gateway = env::var("RDI_DM_GATEWAY_PORT")?.parse()?;
    let pool = create(game, &identity, &ops[0])?;
    let host = pool.paths().host();
    let runtime = Handle::current();
    let mut election = Election::new(identity.clone(), host)?;
    let mut previous: Option<Session> = None;
    for (index, op) in ops.iter().enumerate().skip(1) {
        let base = submit::registration_base(&pool, election.owner_version(&|| Ok(()))?)?;
        let (tunnel, session) = runtime.block_on(registration::register(
            identity.clone(),
            host,
            gateway,
            base,
        ))?;
        let outcome = (|| -> Result<_> {
            if let Some(old) = previous {
                ensure!(session.session != old.session);
                let mut stale = Http::new(identity.clone(), &identity.origin, Some(old))?;
                let failure = remote::status(&mut stale, old, &|| Ok(()))
                    .expect_err("stale gateway session accepted");
                ensure!(
                    failure.reason() == Some("SessionUnavailable"),
                    "{failure:?}"
                );
                println!(
                    "new session {} rejected old session {}",
                    session.session, old.session
                );
            } else {
                checkpoint::chunks(identity.clone(), session)?;
            }
            let sealed = rebuild(&pool, session, op)?;
            ensure!(tunnel.is_ready(session.session));
            checkpoint::commit(
                identity.clone(),
                &pool,
                session,
                &sealed,
                index + 1 == ops.len(),
            )?;
            ensure!(tunnel.is_ready(session.session));
            sealed.target().version()
        })();
        runtime.block_on(tunnel.shutdown())?;
        runtime.block_on(registration::offline(identity.clone(), host, outcome?))?;
        previous = Some(session);
    }
    Ok(host)
}

pub(super) async fn replay(root: &Path, games: &Sessions) -> Result<()> {
    let host = Instance::load(root, "host")?;
    let guest = Instance::load(root, "guest")?;
    ensure!(host.account_id != guest.account_id && host.origin == guest.origin);
    let owner = host.account()?;
    let mut identity = Identity::new(owner.server(), &owner.uid()?)?;
    identity.origin.clone_from(&host.origin);
    let id = tokio::task::spawn_blocking(move || write(&host.cwd, identity)).await??;
    owner
        .dm_invite(id, guest.qq.as_deref().context("missing guest qq")?)
        .await?;
    takeover::open(root, games, id).await
}

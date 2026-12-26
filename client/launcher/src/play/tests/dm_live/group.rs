//! Several real NeoForge processes sharing one host, with one account and cache per process.
use super::*;
use rdi_dm::{client::cache::SessionState, wire::Version};
use std::collections::HashSet;
use std::time::Instant;

pub(super) fn is_group(case: &str) -> bool {
    matches!(
        case,
        "rotation" | "rust-rotation" | "pressure" | "rust-pressure"
    )
}

struct Player {
    name: String,
    game: Instance,
    id: String,
    session: Value,
}

impl Player {
    async fn start(&mut self, games: &Sessions, visitor: Option<Uuid>) -> Result<()> {
        self.id = self.game.start(games, &self.name, visitor).await?;
        self.session = Value::Null;
        Ok(())
    }

    async fn guest(&mut self, games: &Sessions, host: Uuid, managed: bool) -> Result<()> {
        let link = self
            .game
            .wait(games, &self.id, "guest", |state, dm| {
                state["state"] == "multiplayer"
                    && dm["state"] == "Guest"
                    && !dm["confirmed"].is_null()
            })
            .await?;
        let status = query(games, &self.id, &link).await?;
        check_writer(&status, managed)?;
        ensure!(status["hostId"] == host.to_string() && status["hosting"] == false);
        self.session = status["dmSessionId"].clone();
        ensure!(self.session.is_string());
        Ok(())
    }

    fn pool(&self, host: Uuid) -> Result<WorldPool> {
        let paths = CachePaths::new(
            &self.game.cwd,
            &self.game.origin,
            self.game.account_id,
            host,
        )?;
        WorldPool::open(paths, || false)
    }

    async fn close(&self, games: &Sessions, host: Uuid, managed: bool) -> Result<Version> {
        let link = games.connection(&self.id)?;
        games.stop(&self.id, false)?;
        exited(games, &self.id, &self.name).await?;
        let progress = link
            .events()
            .borrow()
            .progress
            .clone()
            .context("missing host final event")?;
        ensure!(
            progress["phase"] == "finished" && progress["sync"] == "confirmed",
            "{progress}"
        );
        let pool = self.pool(host)?;
        let manifest = pool
            .current(true)?
            .context("missing or corrupt host cache")?;
        let version = manifest.version()?;
        if let Some(meta) = pool.read_session_meta()? {
            ensure!(meta.state == SessionState::Clean && meta.pending_upload.is_none());
            ensure!(version == meta.last_confirmed);
        } else {
            // Kotlin deletes the clean world and its metadata when the final upload succeeds.
            ensure!(
                !managed && !pool.paths().hosting().exists(),
                "missing host metadata"
            );
        }
        Ok(version)
    }

    async fn leave(&self, games: &Sessions) -> Result<()> {
        games.stop(&self.id, false)?;
        exited(games, &self.id, &self.name).await
    }
}

fn players(root: &Path, count: usize) -> Result<Vec<Player>> {
    let mut group = Vec::new();
    let mut ids = HashSet::new();
    let mut dirs = HashSet::new();
    for index in 0..count {
        let name = match index {
            0 => "host".to_owned(),
            1 => "guest".to_owned(),
            _ => format!("guest{index}"),
        };
        let game = Instance::load(root, &name)?;
        ensure!(ids.insert(game.account_id) && dirs.insert(game.cwd.canonicalize()?));
        ensure!(game.cwd == root.join(&name));
        group.push(Player {
            name,
            game,
            id: String::new(),
            session: Value::Null,
        });
    }
    ensure!(group.iter().all(|p| p.game.origin == group[0].game.origin));
    Ok(group)
}

async fn create(games: &Sessions, group: &mut [Player], managed: bool) -> Result<Uuid> {
    let owner = &mut group[0];
    owner.start(games, None).await?;
    owner
        .game
        .wait(games, &owner.id, "singleplayer", |s, _| {
            s["state"] == "singleplayer" && owner.game.cwd.join("fixture").exists()
        })
        .await?;
    fs::write(owner.game.cwd.join("do-create"), [])?;
    let link = owner
        .game
        .wait(games, &owner.id, "initial checkpoint", |_, dm| {
            dm["state"] == "Connected" && dm["confirmed"]["sequence"].as_u64().unwrap_or(0) >= 2
        })
        .await?;
    let status = query(games, &owner.id, &link).await?;
    check_writer(&status, managed)?;
    ensure!(status["hosting"] == true);
    let host = serde_json::from_value(status["hostId"].clone())?;
    let client = owner.game.account()?;
    for guest in &group[1..] {
        client
            .dm_invite(host, guest.game.qq.as_deref().context("missing guest qq")?)
            .await?;
    }
    let members = client.dm_members(host).await?;
    ensure!(
        group
            .iter()
            .all(|p| members.iter().any(|m| m.id == p.game.account_id))
    );
    Ok(host)
}

async fn online(games: &Sessions, group: &[Player], owner: usize, round: u32) -> Result<Value> {
    let host = &group[owner];
    let path = host.game.cwd.join(format!("visitors-{round}"));
    let command = host.game.cwd.join("round");
    fs::write(command.with_extension("tmp"), round.to_string())?;
    fs::rename(command.with_extension("tmp"), command)?;
    let link = host
        .game
        .wait(games, &host.id, "simultaneous visit", |_, dm| {
            dm["state"] == "Connected" && path.is_file()
        })
        .await?;
    let status = query(games, &host.id, &link).await?;
    let visits: Vec<(Uuid, u64)> = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(visits.len() == group.len() - 1);
    for (index, player) in group.iter().enumerate() {
        if index == owner {
            continue;
        }
        ensure!(
            visits
                .iter()
                .any(|(id, ms)| *id == player.game.account_id && *ms > 75_000)
        );
        let link = games.connection(&player.id)?;
        let state = link.events().borrow().clone();
        ensure!(state.state.context("missing game state")?["state"] == "multiplayer");
        let guest = query(games, &player.id, &link).await?;
        ensure!(guest["state"] == "Guest" && guest["dmSessionId"] == player.session);
    }
    Ok(
        json!({"host": host.game.account_id, "gateway": status["sessionId"],
              "visits": visits, "confirmed": status["confirmed"]}),
    )
}

async fn winner(
    games: &Sessions,
    group: &[Player],
    owner: usize,
    host: Uuid,
    base: Version,
    managed: bool,
) -> Result<usize> {
    timeout(Duration::from_secs(180), async {
        loop {
            for (index, player) in group.iter().enumerate() {
                if index == owner {
                    continue;
                }
                ensure!(
                    games.session_alive(&player.id),
                    "{} quit during election",
                    player.name
                );
                let link = games.connection(&player.id)?;
                let status = link.events().borrow().dm.clone().unwrap_or_default();
                ensure!(status["failure"].is_null(), "{status}");
                if status["state"] != "Connected" {
                    continue;
                }
                let status = query(games, &player.id, &link).await?;
                check_writer(&status, managed)?;
                ensure!(status["hosting"] == true && status["hostId"] == host.to_string());
                if managed {
                    ensure!(
                        status["dmSessionId"] == player.session,
                        "changed DM session"
                    );
                }
                let path = player
                    .game
                    .cwd
                    .join("rdi/dm/hosting")
                    .join(host.to_string())
                    .join("session-meta.json");
                let meta: Value = serde_json::from_slice(&fs::read(path)?)?;
                ensure!(meta["openedBase"] == serde_json::to_value(base)?);
                wait_for_marker(&player.game, "verified").await?;
                return Ok(index);
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("election timed out")?
}

pub(super) async fn run(root: &Path, games: &Sessions, case: &str) -> Result<()> {
    let pressure = case.ends_with("pressure");
    let managed = case.starts_with("rust-");
    let mut group = players(root, if pressure { 9 } else { 3 })?;
    let rounds = if pressure {
        0
    } else {
        env::var("RDI_DM_LIVE_ROUNDS")
            .unwrap_or_else(|_| "10".into())
            .parse::<u32>()?
    };
    ensure!(pressure || (1..=10).contains(&rounds));
    let host = create(games, &mut group, managed).await?;
    for guest in &mut group[1..] {
        guest.start(games, Some(host)).await?;
        if pressure {
            sleep(Duration::from_secs(4)).await;
        }
    }
    for guest in &mut group[1..] {
        guest.guest(games, host, managed).await?;
    }
    let mut owner = 0;
    let mut base = None;
    for round in 1..=rounds.max(1) {
        let mut report = online(games, &group, owner, round).await?;
        if pressure {
            for guest in &group[1..] {
                guest.leave(games).await?;
            }
            fs::write(
                root.join("pressure.json"),
                serde_json::to_vec_pretty(&report)?,
            )?;
            break;
        }
        let started = Instant::now();
        let old = group[owner].close(games, host, managed).await?;
        ensure!(base.is_none_or(|v: Version| old.sequence > v.sequence));
        base = Some(old);
        let next = winner(games, &group, owner, host, old, managed).await?;
        let published = started.elapsed().as_millis();
        let loser = (0..group.len())
            .find(|i| *i != owner && *i != next)
            .unwrap();
        let old_session = group[loser].session.clone();
        group[loser].guest(games, host, managed).await?;
        ensure!(
            group[loser].session != old_session,
            "losing visitor did not reconnect"
        );
        report["next"] = json!(group[next].game.account_id);
        report["loser"] = json!(group[loser].game.account_id);
        report["dmSessionId"] = group[next].session.clone();
        report["hostId"] = json!(host);
        report["joinedAtMs"] = json!(chrono::Utc::now().timestamp_millis());
        report["base"] = json!(old);
        report["publishedMs"] = json!(published);
        report["rejoinedMs"] = json!(started.elapsed().as_millis());
        report["restored"] = json!(fs::read_to_string(group[next].game.cwd.join("verified"))?);
        fs::remove_file(group[next].game.cwd.join("verified"))?;
        fs::write(
            root.join(format!("round-{round}.json")),
            serde_json::to_vec_pretty(&report)?,
        )?;
        println!("round {round}: {report}");
        if round < rounds {
            group[owner].start(games, Some(host)).await?;
            group[owner].guest(games, host, managed).await?;
        } else {
            group[loser].leave(games).await?;
        }
        owner = next;
    }
    let last = group[owner].close(games, host, managed).await?;
    ensure!(base.is_none_or(|v| last.sequence > v.sequence));
    fs::write(root.join("last-owner"), &group[owner].name)?;
    fs::write(root.join("last-confirmed.json"), serde_json::to_vec(&last)?)?;
    ensure!(!games.awaiting_games());
    Ok(())
}

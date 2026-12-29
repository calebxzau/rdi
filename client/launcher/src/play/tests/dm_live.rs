//! Run only via plans/dm/tools/live in a fresh, isolated Windows workspace.
//! Use the launcher's child guard, PID check, IPC dispatcher, shutdown and journal.
use super::*;
mod checkpoint;
mod faults;
mod group;
mod modpack;
mod registration;
mod takeover;
mod writer;
use crate::{
    api::{Client, server::ServerApi},
    dm::identity::Identity,
    ipc::{self, wire::Codec},
};
use rdi_dm::client::cache::{CachePaths, WorldPool};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, fs, time::Duration};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Instance {
    #[serde(default)]
    runtime: Option<(String, String)>,
    program: String,
    args: Vec<String>,
    cwd: PathBuf,
    account_id: Uuid,
    legacy_oid: String,
    origin: String,
    ticket_url: String,
    qq: Option<String>,
}

impl Instance {
    fn load(root: &Path, name: &str) -> Result<Self> {
        let config = Self::read_config(root, name)?;
        ensure!(!config.cwd.join("rdi").exists() && !config.cwd.join("saves").exists());
        Ok(config)
    }

    fn read_config(root: &Path, name: &str) -> Result<Self> {
        let config: Self = serde_json::from_slice(&fs::read(root.join(format!("{name}.json")))?)?;
        ensure!(config.program == "java.exe" && config.cwd.is_absolute());
        ensure!(config.cwd.canonicalize()?.starts_with(root.canonicalize()?));
        for address in [&config.ticket_url, &config.origin] {
            let url = reqwest::Url::parse(address)?;
            if config.origin.starts_with("https://127.0.0.2:") {
                ensure!(url.scheme() == "https" && url.host_str() == Some("127.0.0.2"));
            } else {
                ensure!(url.scheme() == "http" && url.host_str() == Some("127.0.0.1"));
            }
        }
        Ok(config)
    }

    // The local QoS fixture assigns separate loopback ports per player, all
    // forwarding to the same isolated Master. Each user keeps a stable origin.
    fn shares_master(&self, other: &Self) -> bool {
        self.origin == other.origin
            || (env::var_os("RDI_DM_LIVE_QOS").is_some()
                && self.origin.starts_with("https://127.0.0.2:")
                && other.origin.starts_with("https://127.0.0.2:"))
    }

    fn account(&self) -> Result<Client> {
        let base = self
            .ticket_url
            .strip_suffix("/player/dm-ticket")
            .context("ticket URL")?;
        let mut server = ServerApi::with_token(base, "local-test-only")
            .with_dm_origin(base)
            .with_identity(&self.legacy_oid, self.account_id);
        server.test_game_origin = Some(self.origin.trim_end_matches('/').to_owned());
        server.clients = server.clients.with_api(if self.origin.starts_with("https://") {
            let ca = self
                .cwd
                .parent()
                .context("missing workspace")?
                .join("ca.pem");
            crate::dm::launch::loopback_tls_client(&fs::read(ca)?)?
        } else {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?
        });
        let mut client = Client::for_test(server, &self.legacy_oid, "LocalProbe");
        client.test_dm_base = Some(self.origin.trim_end_matches('/').to_owned());
        Ok(client)
    }

    async fn start(&self, games: &Sessions, label: &str, visitor: Option<Uuid>) -> Result<String> {
        let id = games
            .admit_room(label, label, false)?
            .context("duplicate game")?;
        let account = self.account()?;
        let mut identity = Identity::new(account.server())?;
        // The isolated dm-master uses an ephemeral port instead of port 15566.
        identity.origin.clone_from(&self.origin);
        let mut command = vec![self.program.clone()];
        games.ipc_args(&id, &mut command).await?;
        let runtime = self
            .runtime
            .as_ref()
            .map_or(("1.21.1", "neoforge"), |(mc, loader)| {
                (mc.as_str(), loader.as_str())
            });
        let rollback = label == "rollback";
        let managed =
            !rollback && env::var("RDI_DM_LIVE_CASE").is_ok_and(|case| case.starts_with("rust-"));
        if env::var("RDI_DM_LIVE_DEFAULT").as_deref() == Ok("1") {
            let root = self.cwd.parent().context("missing live workspace")?;
            let core = root.join(if rollback {
                "rollback-core.jar"
            } else {
                "core.jar"
            });
            let local = crate::dm::capabilities::for_game(runtime.0, runtime.1, true);
            let backend = crate::dm::launch::configure_for_game(
                local,
                &mut identity,
                &self.cwd,
                core,
                visitor,
                &mut command,
            )
            .await?
            .context("DM was disabled for the isolated game")?;
            ensure!(identity.managed == managed && identity.launcher_tunnel == managed);
            if self.origin.starts_with("https://") {
                ensure!(
                    command
                        .iter()
                        .any(|a| a == "-Drdi.dm.managedNetwork=service")
                );
                crate::dm::launch::bind_loopback_tls(&mut identity, &self.cwd)?;
            }
            println!(
                "{label} selected {backend} from installed Core for {}",
                self.origin
            );
        } else if managed {
            identity.select_managed(&self.cwd, &self.cwd)?;
            ensure!(identity.managed);
            command.push("-Drdi.dm.writer=launcher".into());
            if tunnel() {
                identity.select_tunnel()?;
                command.push("-Drdi.dm.tunnel=launcher".into());
            }
        }
        if let Some(host) = visitor {
            if !rollback && !managed && !group::is_group(&env::var("RDI_DM_LIVE_CASE")?) {
                identity.configure_visitor(host, &self.cwd)?;
                ensure!(
                    identity.prefetch_host == Some(host),
                    "visitor trial missing"
                );
                command.push("-Drdi.dm.prefetch=rust".into());
            }
            command.push(format!("-Drdi.dm.open={host}"));
        }
        command.extend_from_slice(&self.args);
        if visitor.is_some()
            && (rollback || managed || group::is_group(&env::var("RDI_DM_LIVE_CASE")?))
        {
            // The original owner can rejoin as a visitor with the same cache.
            command.insert(command.len() - 1, "-Dprobe.role=guest".into());
        }
        games.bind_dm(&id, identity)?;
        games.expect_game_tools(&id);
        spawn_and_watch(games, &id, &command, &self.cwd, label, None, Some(runtime))?;
        println!("{label} started {id}");
        Ok(id)
    }

    async fn wait(
        &self,
        games: &Sessions,
        id: &str,
        phase: &str,
        ready: impl Fn(&Value, &Value) -> bool,
    ) -> Result<ipc::Session> {
        timeout(Duration::from_secs(180), async {
            loop {
                ensure!(games.session_alive(id), "{id} exited before {phase}");
                if let Ok(error) = fs::read_to_string(self.cwd.join("failed")) {
                    anyhow::bail!("probe failed: {error}");
                }
                if let Ok(link) = games.connection(id) {
                    let status = link.events().borrow().clone();
                    ensure!(!status.closed, "game IPC closed before {phase}");
                    let state = status.state.unwrap_or_default();
                    let dm = status.dm.unwrap_or_default();
                    // A route failure and a deliberately interrupted visitor
                    // download both have scheduled retries. Neither counts as
                    // success until the game clears the error and confirms a version.
                    let interrupted = dm["state"] == "Guest"
                        && env::var("RDI_DM_LIVE_INTERRUPT").as_deref() == Ok("1")
                        && dm["failure"]
                            .as_str()
                            .is_some_and(|e| e.starts_with("DM download interrupted"));
                    if dm["failure"].is_string() && (dm["state"] == "Retrying" || interrupted) {
                        sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                    ensure!(
                        dm["failure"].is_null()
                            || dm["state"] == "Failed" && phase == "recovery refused",
                        "{dm}"
                    );
                    if status.ready && status.responsive && ready(&state, &dm) {
                        println!("{id} {phase}: {state} {dm}");
                        return Ok(link);
                    }
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .with_context(|| format!("{id} timeout waiting for {phase}"))?
    }
}

fn tunnel() -> bool {
    env::var("RDI_DM_LIVE_TUNNEL").as_deref() == Ok("1")
}

fn check_writer(status: &Value, managed: bool) -> Result<()> {
    let mut expected = json!(["join", "host", "takeover"]);
    if managed {
        let capabilities = expected.as_array_mut().unwrap();
        capabilities.extend([json!("prefetch"), json!("launcherWriter")]);
        if tunnel() {
            capabilities.push(json!("launcherTunnel"));
        }
    }
    ensure!(status["writer"] == if managed { "launcher" } else { "game" });
    ensure!(status["capabilities"] == expected, "negotiated {status}");
    Ok(())
}

async fn query(games: &Sessions, id: &str, link: &ipc::Session) -> Result<Value> {
    ensure!(link.supports("dm.session.v1") && link.supports("dm.ticket.v1"));
    let (codec, body) = link
        .call(
            "dm.query",
            Codec::Json,
            b"{}".to_vec(),
            Duration::from_secs(10),
        )
        .await?;
    ensure!(codec == Codec::Json);
    let status: Value = serde_json::from_slice(&body)?;
    let dm = games.dm_session(id).context("session missing")?;
    dm.validate_status(&status)?;
    ensure!(dm.attached() && dm.describe(&status).is_some());
    Ok(status)
}

async fn exited(games: &Sessions, id: &str, label: &str) -> Result<()> {
    timeout(Duration::from_secs(65), async {
        while games.session_alive(id) || games.alive_count(label) > 0 {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("game or DM worker still holds the version")?;
    ensure!(games.reserve_pack_removal(label).is_ok());
    Ok(())
}

async fn wait_for_marker(host: &Instance, marker: &str) -> Result<()> {
    timeout(Duration::from_secs(15), async {
        while !host.cwd.join(marker).is_file() {
            if let Ok(error) = fs::read_to_string(host.cwd.join("failed")) {
                anyhow::bail!("probe failed: {error}");
            }
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .with_context(|| format!("timeout waiting for {marker}"))?
}

async fn visit(
    root: &Path,
    host: &Instance,
    games: &Sessions,
    host_id: Uuid,
    verify_player: bool,
) -> Result<()> {
    let guest = Instance::load(root, "guest")?;
    ensure!(guest.account_id != host.account_id && guest.shares_master(host));
    let owner = host.account()?;
    owner
        .dm_invite(host_id, guest.qq.as_deref().context("missing guest qq")?)
        .await?;
    ensure!(
        owner
            .dm_members(host_id)
            .await?
            .iter()
            .any(|m| m.id == guest.account_id)
    );
    let id = guest.start(games, "guest", Some(host_id)).await?;
    let link = guest
        .wait(games, &id, "prefetched", |s, dm| {
            s["state"] == "multiplayer" && dm["state"] == "Guest" && !dm["confirmed"].is_null()
        })
        .await?;
    let status = query(games, &id, &link).await?;
    ensure!(status["capabilities"] == json!(["join", "prefetch"]));
    ensure!(status["hostId"] == host_id.to_string() && status["hosting"] == false);
    if verify_player {
        wait_for_marker(host, "guest-marker").await?;
    }
    games.stop(&id, false)?;
    exited(games, &id, "guest").await?;
    ensure!(
        games
            .views()
            .iter()
            .any(|v| v.id == id && v.exit_message.as_deref() == Some("已退出")),
        "abnormal visitor exit"
    );
    if verify_player {
        wait_for_marker(host, "guest-saved").await?;
    }
    let paths = CachePaths::new(&guest.cwd, &guest.origin, guest.account_id, host_id)?;
    ensure!(!paths.hosting().exists(), "visitor created a hosted world");
    let pool = WorldPool::open(paths, || false)?;
    let manifest = pool
        .current(true)?
        .context("missing or corrupt visitor cache")?;
    ensure!(serde_json::to_value(manifest.version()?)? == status["confirmed"]);
    println!("guest cache verified {}", status["confirmed"]);
    Ok(())
}

fn public_takeover() -> bool {
    env::var("RDI_DM_LIVE_PUBLIC").as_deref() == Ok("1")
}

fn admin_takeover() -> bool {
    env::var("RDI_DM_LIVE_ADMIN").as_deref() == Ok("1")
}

async fn managed_visitor(
    root: &Path,
    host: &Instance,
    games: &Sessions,
    host_id: Uuid,
) -> Result<(Instance, String, Value)> {
    let mut guest = Instance::load(root, "guest")?;
    ensure!(guest.account_id != host.account_id && guest.shares_master(host));
    if admin_takeover() {
        use crate::api::dm::{DirectoryEntry, Role};
        let client = guest.account()?;
        let page = client.dm_directory(None, 1).await?;
        let [DirectoryEntry::Accessible(entry)] = page.items.as_slice() else {
            anyhow::bail!("expected a private host accessible to the configured DM admin");
        };
        ensure!(entry.id == host_id && !entry.is_public && entry.role == Role::Owner);
        ensure!(entry.creator_id == host.account_id && entry.member_count == Some(1));
        ensure!(client.dm_hosts().await?.is_empty() && client.dm_public_hosts(None, 1).await?.items.is_empty());
        let members = client.dm_members(host_id).await?;
        ensure!(members.len() == 1 && members[0].id == host.account_id);
        client.dm_rename(host_id, "Admin managed").await?;
        ensure!(host.account()?.dm_host(host_id).await?.name == "Admin managed");
        client.dm_rename(host_id, &entry.name).await?;
        println!("uninvited system admin managed a private DM host");
    } else if public_takeover() {
        let client = guest.account()?;
        let page = client.dm_public_hosts(None, 1).await?;
        ensure!(page.items.len() == 1 && page.items[0].id == host_id);
        ensure!(page.items[0].is_public && page.items[0].role == crate::api::dm::Role::Guest);
        ensure!(client.dm_hosts().await?.is_empty());
        ensure!(client.dm_members(host_id).await.is_err());
        println!("uninvited guest verified on public page");
    } else {
        host.account()?
            .dm_invite(host_id, guest.qq.as_deref().context("missing guest qq")?)
            .await?;
    }
    if modpack::enabled() {
        modpack::visitor(host, &mut guest, host_id).await?;
    }
    let id = guest.start(games, "guest", Some(host_id)).await?;
    let link = guest
        .wait(games, &id, "managed visitor", |s, dm| {
            s["state"] == "multiplayer" && dm["state"] == "Guest" && !dm["confirmed"].is_null()
        })
        .await?;
    let status = query(games, &id, &link).await?;
    ensure!(status["writer"] == "launcher" && status["hostId"] == host_id.to_string());
    ensure!(
        status["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "takeover")
    );
    wait_for_marker(host, "guest-marker").await?;
    if public_takeover() && env::var("RDI_DM_LIVE_CHUNKS").as_deref() == Ok("1") {
        wait_for_marker(host, "chunks-complete").await?;
        let owner = host.account()?;
        let snapshot = owner.dm_owner_chunks(host_id).await?;
        ensure!(snapshot.chunks.len() == 1 && snapshot.revision == 4);
        let (key, player) = snapshot.chunks.first_key_value().unwrap();
        ensure!(*player == guest.account_id);
        ensure!(guest.account()?.dm_remove_chunk(host_id, snapshot.revision, key).await.is_err());
        let result = owner.dm_remove_chunk(host_id, snapshot.revision, key).await?;
        ensure!(result == (rdi_dm::client::sync_chunks::Outcome::Removed, 5));
        println!("creator removed the visitor's sync mark during play");
    }
    guest
        .wait(games, &id, "continuous visit", |s, dm| {
            s["state"] == "multiplayer"
                && dm["dmSessionId"] == status["dmSessionId"]
                && host.cwd.join("guest-75s").is_file()
        })
        .await?;
    Ok((guest, id, status["dmSessionId"].clone()))
}

async fn check_handoff(
    games: &Sessions,
    guest: Instance,
    id: String,
    session: Value,
    host_id: Uuid,
) -> Result<()> {
    let link = guest
        .wait(games, &id, "same instance takeover", |_, dm| {
            dm["state"] == "Connected" && guest.cwd.join("takeover-published").is_file()
        })
        .await?;
    let status = query(games, &id, &link).await?;
    ensure!(
        status["writer"] == "launcher"
            && status["hostId"] == host_id.to_string()
            && status["dmSessionId"] == session
            && status["hosting"] == true
    );
    println!(
        "takeover {}",
        fs::read_to_string(guest.cwd.join("saved-marker"))?
    );
    games.begin_close();
    exited(games, &id, "guest").await?;
    let progress = link
        .events()
        .borrow()
        .progress
        .clone()
        .context("missing takeover final event")?;
    ensure!(progress["sync"] == "confirmed", "{progress}");
    let paths = CachePaths::new(&guest.cwd, &guest.origin, guest.account_id, host_id)?;
    let pool = WorldPool::open(paths, || false)?;
    let version = pool
        .current(true)?
        .context("missing new host checkpoint")?
        .version()?;
    ensure!(
        pool.read_session_meta()?
            .context("missing metadata")?
            .last_confirmed
            == version
    );
    println!("new host committed {version:?}");
    Ok(())
}

async fn scenario(root: &Path, games: &Sessions, case: &str) -> Result<()> {
    let mut host = Instance::load(root, "host")?;
    if modpack::enabled() {
        ensure!(case == "rust-takeover");
        modpack::owner(&mut host).await?;
    }
    let id = host.start(games, "host", None).await?;
    host.wait(games, &id, "singleplayer", |s, _| {
        s["state"] == "singleplayer" && host.cwd.join("saved-marker").exists()
    })
    .await?;
    fs::write(host.cwd.join("do-create"), [])?;
    let link = host
        .wait(games, &id, "periodic save", |_, dm| {
            dm["state"] == "Connected" && dm["confirmed"]["sequence"].as_u64().unwrap_or(0) >= 2
        })
        .await?;
    let status = query(games, &id, &link).await?;
    ensure!(status["hosting"] == true);
    check_writer(&status, case.starts_with("rust-"))?;
    let host_id = serde_json::from_value(status["hostId"].clone())?;
    let reopen = env::var("RDI_DM_LIVE_MANUAL_REJOIN").as_deref() == Ok("1");
    ensure!(!reopen || case == "rust-title");
    if public_takeover() {
        ensure!(case == "rust-takeover");
        let guest = Instance::load(root, "guest")?.account()?;
        ensure!(guest.dm_host(host_id).await.is_err());
        fs::write(host.cwd.join("do-leave"), [])?;
        host.wait(games, &id, "title before publishing", |s, dm| {
            s["state"] == "title" && dm["dmSessionId"].is_null()
        }).await?;
        takeover::rejoin(&host, games, &id, &link, host_id, &status).await?;
    }
    if case.starts_with("rust-fault-") {
        faults::exercise(root, games, &host, &id, host_id, &link, case).await?;
        if case == "rust-fault-timeout" {
            return Ok(());
        }
    }
    if matches!(case, "guest" | "takeover") {
        visit(root, &host, games, host_id, case == "takeover").await?;
    }
    let guest = if case == "rust-takeover" {
        Some(managed_visitor(root, &host, games, host_id).await?)
    } else {
        None
    };
    ensure!(games.reserve_pack_removal("host").is_err());
    match case {
        "game" => fs::write(host.cwd.join("do-stop"), [])?,
        "title" | "rust-title" => {
            fs::write(host.cwd.join("do-leave"), [])?;
            let title = host
                .wait(games, &id, "title", |s, dm| {
                    s["state"] == "title" && dm["dmSessionId"].is_null()
                })
                .await?;
            ensure!(
                !games
                    .dm_session(&id)
                    .context("IPC not reusable")?
                    .attached()
            );
            ensure!(
                title
                    .events()
                    .borrow()
                    .progress
                    .as_ref()
                    .is_some_and(|p| p["sync"] == "confirmed")
            );
            if reopen {
                takeover::rejoin(&host, games, &id, &link, host_id, &status).await?;
            }
            games.begin_close();
        }
        "disconnect" => {
            link.close();
            timeout(Duration::from_secs(5), async {
                while games.dm_session(&id).is_some() {
                    sleep(Duration::from_millis(100)).await;
                }
            })
            .await?;
            fs::write(host.cwd.join("check-alive"), [])?;
            timeout(Duration::from_secs(10), async {
                while !host.cwd.join("alive").exists() {
                    sleep(Duration::from_millis(100)).await;
                }
            })
            .await?;
            ensure!(games.reserve_pack_removal("host").is_err());
            fs::write(host.cwd.join("do-stop"), [])?;
        }
        "force" => games.stop(&id, true)?,
        "rust-force" | "rust-esc" => {
            games.begin_close();
            timeout(Duration::from_secs(30), async {
                loop {
                    if games.prompt().is_some_and(|(key, _)| key == id)
                        && host.cwd.join("delaying-local-save").is_file()
                    {
                        break;
                    }
                    sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .context("missing overdue local save")?;
            ensure!(games.reserve_pack_removal("host").is_err());
            games.force_stalled(&id);
        }
        "takeover" | "rust-takeover" => games.stop(&id, false)?,
        "launcher" | "guest" | "rust-host" | "rust-fault-restart" | "rust-fault-wait" => {
            games.begin_close();
            games.begin_close();
            ensure!(games.awaiting_games());
        }
        _ => anyhow::bail!("unexpected case"),
    }
    exited(games, &id, "host").await?;
    let view = games.views().into_iter().find(|v| v.id == id).unwrap();
    let message = view.exit_message.context("missing exit message")?;
    let progress = link.events().borrow().progress.clone();
    println!("{case} host exit {message} {progress:?}");
    let received = !matches!(case, "disconnect" | "force" | "rust-force" | "rust-esc");
    if received {
        ensure!(message.contains("已退出") && message.contains("同步完成"));
        let progress = progress.context("missing final event")?;
        // Returning to title already confirmed and detached the host above.
        // Closing the idle game is a separate shutdown with no active world.
        let expected = if matches!(case, "title" | "rust-title") && !reopen {
            "not_applicable"
        } else {
            "confirmed"
        };
        ensure!(progress["phase"] == "finished" && progress["sync"] == expected);
    } else {
        ensure!(message.contains("同步未确认"));
    }
    if matches!(case, "rust-force" | "rust-esc") {
        use rdi_dm::client::{
            cache::SessionState,
            session::{self, Choice},
        };
        let paths = CachePaths::new(&host.cwd, &host.origin, host.account_id, host_id)?;
        let pool = WorldPool::open(paths, || false)?;
        let meta = pool
            .read_session_meta()?
            .context("missing interrupted host record")?;
        ensure!(meta.state == SessionState::FinalSaveFailed && meta.pending_upload.is_none());
        let recovery = session::inspect(&pool, meta.last_confirmed)?;
        ensure!(
            recovery.choice() == Choice::DamagedWorld,
            "expected explicit local recovery choice"
        );
        println!(
            "interrupted local save {:?} {:?}",
            meta.last_confirmed,
            recovery.choice()
        );
        if case == "rust-esc" {
            drop(pool);
            takeover::cancel(root, &host, host_id, meta.last_confirmed).await?;
        } else if env::var_os("RDI_DM_LIVE_RECOVERY").is_some() {
            drop(pool);
            faults::recover(root, &host, host_id, meta.last_confirmed).await?;
        }
    }
    ensure!(
        games.with(|inner| inner
            .list
            .iter()
            .find(|g| g.id == id)
            .unwrap()
            .lifecycle
            .restart_safe())
            == received
    );
    if let Some((guest, guest_id, session)) = guest {
        ensure!(games.awaiting_games());
        let visitor = guest.account()?;
        check_handoff(games, guest, guest_id, session, host_id).await?;
        if admin_takeover() {
            let detail = visitor.dm_host(host_id).await?;
            ensure!(!detail.is_public && detail.creator_id == host.account_id);
            ensure!(detail.role == crate::api::dm::Role::Owner && visitor.dm_hosts().await?.is_empty());
        }
        if public_takeover() {
            let owner = host.account()?;
            ensure!(owner.dm_members(host_id).await?.len() == 1);
            timeout(Duration::from_secs(30), async {
                while !owner.dm_host_detail(host_id).await?.is_idle() {
                    sleep(Duration::from_millis(250)).await;
                }
                Ok::<_, anyhow::Error>(())
            }).await??;
            owner.dm_set_public(host_id, false).await?;
            ensure!(visitor.dm_host(host_id).await.is_err());
            ensure!(visitor.dm_public_hosts(None, 1).await?.items.is_empty());
            let page = visitor.dm_directory(None, 1).await?;
            ensure!(matches!(page.items.as_slice(),
                [crate::api::dm::DirectoryEntry::Locked { id, .. }] if *id == host_id));
            println!("private again, former guest no longer has access");
        }
    }
    ensure!(!games.awaiting_games());
    if case == "takeover" {
        takeover::open(root, games, host_id).await?;
    }
    if case == "rust-host" && root.join("rollback-core").is_dir() {
        faults::rollback(root, host, host_id).await?;
    }
    timeout(Duration::from_secs(5), async {
        while !recovery::read_strict(&root.join("running_games.json"))?.is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated PG18, live Minecraft and local DM services"]
async fn managed_neoforge_dm() -> Result<()> {
    let root = PathBuf::from(env::var_os("RDI_DM_LIVE_DIR").context("live workspace")?);
    let case = env::var("RDI_DM_LIVE_CASE").unwrap_or_else(|_| "launcher".into());
    if case == "rust-reopen" {
        ensure!(root.is_absolute() && root.join("crashed-games.json").is_file());
        ensure!(!root.join("running_games.json").exists());
        let host = Instance::read_config(&root, "host")?;
        let meta: Value = serde_json::from_slice(&fs::read(root.join("crashed.json"))?)?;
        ensure!(
            meta["accountId"] == host.account_id.to_string()
                && meta["pendingUpload"]["final"] == true
        );
        ensure!(meta["origin"] == host.origin && meta["state"] == "FinalUploadTimedOut");
        fs::remove_file(host.cwd.join("stall-final-upload"))?;
        return faults::recover(
            &root,
            &host,
            serde_json::from_value(meta["hostId"].clone())?,
            serde_json::from_value(meta["lastConfirmed"].clone())?,
        )
        .await;
    }
    ensure!(
        group::is_group(&case)
            || matches!(
                case.as_str(),
                "launcher"
                    | "guest"
                    | "title"
                    | "game"
                    | "force"
                    | "disconnect"
                    | "takeover"
                    | "writer"
                    | "rust-host"
                    | "rust-title"
                    | "rust-force"
                    | "rust-esc"
                    | "rust-takeover"
                    | "rust-fault-restart"
                    | "rust-fault-wait"
                    | "rust-fault-timeout"
            )
    );
    ensure!(!tunnel() || case.starts_with("rust-"));
    ensure!(root.is_absolute() && !root.join("running_games.json").exists());
    let games = Sessions::default();
    games.set_journal(root.join("running_games.json"));
    let result = if group::is_group(&case) {
        group::run(&root, &games, &case).await
    } else if case == "writer" {
        writer::replay(&root, &games).await
    } else {
        scenario(&root, &games, &case).await
    };
    if result.is_err() {
        games.stop_all(true);
    }
    for view in games.views() {
        fs::write(
            root.join(format!("{}.log", view.title)),
            games.lines(&view.id).join("\n"),
        )?;
    }
    result
}

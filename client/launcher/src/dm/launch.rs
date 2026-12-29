//! Select one DM owner before spawning the game. A failed IPC negotiation
//! never starts a second writer in the same game.
use super::{capabilities::Capabilities, identity::Identity, transport};
use crate::api::{dm_route::Route, server::ServerApi};
use anyhow::{Context, Result, ensure};
use std::{fs::File, io::Read, path::Path};
use uuid::Uuid;
use zip::{ZipArchive, result::ZipError};

const MARKER: &str = "META-INF/rdi-dm-launcher-v1";
const CAPABILITIES: &str = "launcherWriter+launcherTunnel+service+ticket";

fn compatible(core: &Path) -> Result<bool> {
    let mut jar = ZipArchive::new(File::open(core)?)?;
    let marker = match jar.by_name(MARKER) {
        Ok(file) => file,
        Err(ZipError::FileNotFound) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let mut value = String::new();
    marker.take(64).read_to_string(&mut value)?;
    ensure!(
        value.strip_suffix('\n').unwrap_or(&value) == CAPABILITIES,
        "当前RDI核心不支持启动器取票，请更新游戏核心"
    );
    Ok(true)
}

pub(crate) fn clear_overrides(jvm: &mut Vec<String>, server: &ServerApi) -> Result<()> {
    let local = |s: &str| {
        reqwest::Url::parse(s).is_ok_and(|url| {
            url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
        })
    };
    let local = local(&server.dm_base()?) && local(&server.base());
    jvm.retain(|arg| {
        let Some(value) = arg.strip_prefix("-Drdi.dm.") else {
            return true;
        };
        match value.split('=').next().unwrap() {
            "server" | "master" | "gateway" | "pack" | "open" | "writer" | "tunnel"
            | "prefetch" | "managedNetwork" => false,
            "devJwt" => false,
            "ticketPublicKey" => local,
            _ => true,
        }
    });
    Ok(())
}

pub(crate) fn check_backend(local: Capabilities) -> Result<()> {
    let rollback = std::env::var("RDI_DM_BACKEND").as_deref() == Ok("kotlin");
    validate_backend(local, rollback)
}

fn validate_backend(local: Capabilities, rollback: bool) -> Result<()> {
    ensure!(
        !local.requires_launcher() || !rollback,
        "Minecraft 1.20.1的DM房间需要启动器管理存档和隧道，请取消RDI_DM_BACKEND=kotlin后重启启动器"
    );
    Ok(())
}

pub(crate) async fn configure_for_game(
    local: Capabilities,
    identity: &mut Identity,
    game: &Path,
    core: std::path::PathBuf,
    host: Option<Uuid>,
    jvm: &mut Vec<String>,
) -> Result<Option<&'static str>> {
    ensure!(local.join, "当前游戏不支持DM房间");
    let mut args = Vec::new();
    let result = if local.requires_launcher() {
        configure_managed_only(local, identity, game, core, &mut args).await
    } else {
        configure(identity, game, core, host, &mut args).await
    };
    match result {
        Ok(backend) => {
            jvm.extend(args);
            Ok(Some(backend))
        }
        Err(error) if host.is_none() => {
            tracing::warn!(%error, "此次单机游戏未启用DM联机");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

// 1.20.1 requires the complete launcher mode, even with legacy trial flags.
async fn configure_managed_only(
    local: Capabilities,
    identity: &mut Identity,
    game: &Path,
    core: std::path::PathBuf,
    jvm: &mut Vec<String>,
) -> Result<&'static str> {
    check_backend(local)?;
    require_core(core).await?;
    configure_service(identity, game, jvm, false).await
}

async fn require_core(core: std::path::PathBuf) -> Result<()> {
    ensure!(
        tokio::task::spawn_blocking(move || compatible(&core))
            .await?
            .context("无法读取RDI核心DM能力，请更新游戏核心")?,
        "当前RDI核心不支持DM房间，请更新游戏核心"
    );
    Ok(())
}

pub(crate) async fn configure(
    identity: &mut Identity,
    game: &Path,
    core: std::path::PathBuf,
    host: Option<Uuid>,
    jvm: &mut Vec<String>,
) -> Result<&'static str> {
    require_core(core).await?;
    let rollback = std::env::var("RDI_DM_BACKEND").as_deref() == Ok("kotlin");
    if !rollback {
        identity.configure_managed(game)?;
        if let Some(host) = host {
            identity.configure_visitor(host, game)?;
        }
        if identity.managed {
            if std::env::var("RDI_DM_TUNNEL").as_deref() == Ok("1") {
                identity.select_tunnel()?;
            }
            return Ok(arguments(identity, jvm));
        }
        if identity.prefetch_host.is_some() {
            jvm.push("-Drdi.dm.prefetch=rust".into());
            return Ok("Rust访客预下载");
        }
    }
    configure_service(identity, game, jvm, rollback).await
}

async fn configure_service(
    identity: &mut Identity,
    game: &Path,
    jvm: &mut Vec<String>,
    rollback: bool,
) -> Result<&'static str> {
    let service = identity.origin.starts_with("https://");
    // Never import an external accelerated route into a loopback trial.
    let route = if service {
        identity.server.dm_route().await?
    } else {
        Route::default()
    };
    jvm.extend(route.jvm_args());
    if rollback {
        return Ok("Kotlin");
    }
    enable(identity, game, route)?;
    Ok(arguments(identity, jvm))
}

fn enable(identity: &mut Identity, game: &Path, route: Route) -> Result<()> {
    ensure!(
        !identity.managed && identity.prefetch_host.is_none(),
        "DM托管模式已选定"
    );
    identity.production = identity.origin.starts_with("https://");
    identity.master_route = route.master;
    identity.tunnel_gateway = route.gateway;
    transport::Route::new(identity)?;
    identity.managed_root = Some(game.canonicalize()?);
    identity.managed = true;
    identity.select_tunnel()
}

fn arguments(identity: &Identity, jvm: &mut Vec<String>) -> &'static str {
    jvm.push("-Drdi.dm.writer=launcher".into());
    if !identity.launcher_tunnel {
        return "Rust存档";
    }
    jvm.push("-Drdi.dm.tunnel=launcher".into());
    if identity.production {
        jvm.push("-Drdi.dm.managedNetwork=service".into());
    }
    "Rust存档和隧道"
}

#[cfg(test)]
pub(crate) fn loopback_tls_client(ca: &[u8]) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .tls_certs_only([reqwest::Certificate::from_pem(ca)?])
        .build()?)
}

#[cfg(test)]
pub(crate) fn bind_loopback_tls(identity: &mut Identity, game: &Path) -> Result<()> {
    let origin = reqwest::Url::parse(&identity.origin)?;
    ensure!(
        origin.scheme() == "https" && origin.host_str() == Some("127.0.0.2")
            && origin.path() == "/" && origin.port().is_some()
    );
    ensure!(identity.server.base().starts_with("https://127.0.0.2:"));
    if !identity.managed {
        // A separate observer checks the last version after returning to title.
        enable(identity, game, Route::default())?;
    }
    ensure!(identity.production && identity.launcher_tunnel);
    identity.server.clients = identity.server.clients.with_api(loopback_tls_client(&std::fs::read(
        game.parent().context("missing workspace")?.join("ca.pem"),
    )?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dm::prefetch::tests::account, test_dir::TestDir};
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn only_a_declared_core_supports_the_combined_backend() -> Result<()> {
        let dir = TestDir::new("core-capabilities");
        let path = dir.join("core.jar");
        for value in [
            None,
            Some("launcherWriter+launcherTunnel+service"),
            Some(CAPABILITIES),
        ] {
            let mut jar = ZipWriter::new(File::create(&path)?);
            if let Some(value) = value {
                jar.start_file(MARKER, SimpleFileOptions::default())?;
                writeln!(jar, "{value}")?;
            }
            jar.finish()?;
            match value {
                None => assert!(!compatible(&path)?),
                Some(CAPABILITIES) => assert!(compatible(&path)?),
                _ => assert!(compatible(&path).is_err()),
            }
        }
        std::fs::write(&path, "broken")?;
        assert!(compatible(&path).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn incompatible_core_only_blocks_an_explicit_dm_request() -> Result<()> {
        let game = TestDir::new("dm-optional-core");
        let core = game.join("core.jar");
        let server = ServerApi::with_token("http://127.0.0.1:65331", "test");
        for marker in [None, Some("launcherWriter+launcherTunnel+service")] {
            if let Some(marker) = marker {
                let mut jar = ZipWriter::new(File::create(&core)?);
                jar.start_file(MARKER, SimpleFileOptions::default())?;
                writeln!(jar, "{marker}")?;
                jar.finish()?;
            }
            for loader in ["forge", "Fabric"] {
                let local = crate::dm::capabilities::for_game("1.20.1", loader, true);
                let mut identity = account(&server);
                let mut args = Vec::new();
                let solo =
                    configure_for_game(local, &mut identity, &game, core.clone(), None, &mut args)
                        .await?;
                assert_eq!(solo, None);
                assert!(!identity.managed && !identity.launcher_tunnel && args.is_empty());
                let err = configure_for_game(
                    local,
                    &mut identity,
                    &game,
                    core.clone(),
                    Some(Uuid::now_v7()),
                    &mut args,
                )
                .await
                .unwrap_err();
                assert!(
                    err.to_string().contains("RDI核心")
                        || err.to_string().contains("RDI_DM_BACKEND=kotlin")
                );
                assert!(!identity.managed && !identity.launcher_tunnel && args.is_empty());
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn minecraft_1201_always_selects_both_launcher_services() -> Result<()> {
        let game = TestDir::new("dm-1201-core");
        let core = game.join("core.jar");
        let mut jar = ZipWriter::new(File::create(&core)?);
        jar.start_file(MARKER, SimpleFileOptions::default())?;
        writeln!(jar, "{CAPABILITIES}")?;
        jar.finish()?;
        let server = ServerApi::with_token("http://127.0.0.1:65331", "test");
        for loader in ["forge", "Fabric"] {
            let local = crate::dm::capabilities::for_game("1.20.1", loader, true);
            let mut identity = account(&server);
            let mut args = Vec::new();
            let result = configure_for_game(
                local,
                &mut identity,
                &game,
                core.clone(),
                Some(Uuid::now_v7()),
                &mut args,
            )
            .await;
            if std::env::var("RDI_DM_BACKEND").as_deref() == Ok("kotlin") {
                assert!(result.is_err() && args.is_empty() && !identity.managed);
            } else {
                assert_eq!(result?, Some("Rust存档和隧道"));
                assert!(identity.managed && identity.launcher_tunnel);
                assert_eq!(
                    args,
                    ["-Drdi.dm.writer=launcher", "-Drdi.dm.tunnel=launcher"]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn only_neoforge_supports_the_kotlin_override() {
        use crate::dm::capabilities::for_game;
        for loader in ["forge", "fabric"] {
            let local = for_game("1.20.1", loader, true);
            assert!(validate_backend(local, false).is_ok());
            let error = validate_backend(local, true).unwrap_err();
            assert!(error.to_string().contains("RDI_DM_BACKEND=kotlin"));
        }
        assert!(validate_backend(for_game("1.21.1", "neoforge", true), true).is_ok());
    }

    #[test]
    fn https_keeps_primary_storage_and_pins_both_accelerators() -> Result<()> {
        let api = ServerApi::with_token("https://primary.example:65331", "test");
        api.switch_base("https://backup.example/api");
        let mut identity = account(&api);
        let game = TestDir::new("dm-production");
        let route = Route {
            master: Some("https://fast.example".into()),
            gateway: Some("gateway.example:3456".into()),
        };
        enable(&mut identity, &game, route.clone())?;
        assert_eq!(identity.origin, "https://primary.example:15566/");
        assert_eq!(identity.master_route, route.master);
        assert_eq!(identity.tunnel_gateway, route.gateway);
        assert!(identity.managed && identity.launcher_tunnel && identity.production);
        let mut args = vec![];
        arguments(&identity, &mut args);
        assert_eq!(
            args,
            [
                "-Drdi.dm.writer=launcher",
                "-Drdi.dm.tunnel=launcher",
                "-Drdi.dm.managedNetwork=service"
            ]
        );
        assert!(enable(&mut identity, &game, route).is_err());
        Ok(())
    }

    #[test]
    fn only_paired_local_http_can_use_test_credentials() -> Result<()> {
        let game = TestDir::new("dm-network");
        for (primary, base, valid) in [
            ("http://127.0.0.1", "http://127.0.0.1:65331", true),
            ("https://primary.example", "http://127.0.0.1", false),
            ("http://127.0.0.1", "https://backup.example", false),
            ("http://remote.example", "http://remote.example", false),
        ] {
            let api = ServerApi::with_token(primary, "test");
            api.switch_base(base);
            let mut identity = account(&api);
            let mut args = [
                "writer=bad",
                "tunnel",
                "managedNetwork=service",
                "devJwt=test",
                "ticketPublicKey=test",
                "server=bad",
                "open=bad",
                "syncSeconds=60",
            ]
            .map(|s| format!("-Drdi.dm.{s}"))
            .to_vec();
            clear_overrides(&mut args, &api)?;
            assert_eq!(args.len(), if valid { 2 } else { 1 });
            assert_eq!(args.last().unwrap(), "-Drdi.dm.syncSeconds=60");
            assert_eq!(
                enable(&mut identity, &game, Route::default()).is_ok(),
                valid
            );
            assert_eq!(identity.managed, valid);
            assert_eq!(identity.launcher_tunnel, valid);
            if valid {
                arguments(&identity, &mut args);
                assert!(!args.iter().any(|a| a.contains("managedNetwork")));
            }
        }
        Ok(())
    }
}

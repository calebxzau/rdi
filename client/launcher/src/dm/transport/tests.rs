use super::*;
use crate::{
    api::server::{ServerApi, tests::read_request},
    dm::prefetch::tests::account,
};
use tokio::{io::AsyncWriteExt, net::TcpListener, time::timeout};

fn production() -> Identity {
    let server = ServerApi::with_token("https://primary.example:65331", "test");
    server.switch_base("https://backup.example/api");
    let mut identity = account(&server);
    identity.production = true;
    identity.managed = true;
    identity.master_route = Some("https://accelerator.example".into());
    identity
}

#[test]
fn speed_cache_tracks_transport_and_network_without_changing_storage_identity() -> Result<()> {
    let identity = production();
    let route = Route::new(&identity)?;
    let network = "10.0.0.4";
    let first = fingerprint(route.active(), network);
    assert_eq!(first, fingerprint(Route::new(&identity)?.active(), network));
    assert_ne!(first, fingerprint(route.active(), "10.0.0.5"));
    route
        .write("/info")?
        .attempt
        .unwrap()
        .failed(Instant::now());
    assert_ne!(first, fingerprint(route.active(), network));
    assert_eq!(route.active().as_str(), identity.origin);
    Ok(())
}

#[test]
fn canonical_origin_and_ticket_issuer_are_independent_of_acceleration() -> Result<()> {
    let mut identity = production();
    let route = Route::new(&identity)?;
    assert_eq!(
        origin(&identity)?.as_str(),
        "https://primary.example:15566/"
    );
    assert_eq!(
        identity.server.api_url("/player/dm-ticket"),
        "https://primary.example:15566/player/dm-ticket"
    );
    assert_eq!(
        route.write("/info")?.url.as_str(),
        "https://accelerator.example/info"
    );
    route
        .write("/info")?
        .attempt
        .unwrap()
        .failed(Instant::now());
    assert_eq!(
        route.write("/info")?.url.as_str(),
        "https://primary.example:15566/info"
    );
    assert_eq!(identity.origin, "https://primary.example:15566/");
    for path in [
        "//other.example/info",
        "/../info",
        "/info?test",
        "/info#anchor",
    ] {
        assert!(route.write(path).is_err());
    }
    for value in [
        "http://accelerator.example",
        "https://user@accelerator.example",
        "https://accelerator.example:0",
        "https://accelerator.example/path",
        "https://accelerator.example?token",
        "https://accelerator.example#fragment",
    ] {
        identity.master_route = Some(value.into());
        assert!(Route::new(&identity).is_err());
    }
    for value in [
        "https://backup.example:15566/",
        "https://primary.example:15566",
        "https://primary.example:15566/path",
        "http://127.0.0.1:15566/",
    ] {
        let mut identity = production();
        identity.origin = value.into();
        assert!(origin(&identity).is_err());
    }
    let mut identity = production();
    identity.production = false;
    assert!(Route::new(&identity).is_err());
    let identity = production();
    identity.server.switch_base("http://backup.example");
    assert!(Route::new(&identity).is_err());
    Ok(())
}

async fn reply(listener: &TcpListener, expected: &str, response: &str) -> Result<()> {
    let (mut socket, _) = timeout(Duration::from_secs(3), listener.accept()).await??;
    let request = read_request(&mut socket).await;
    assert!(request.starts_with(expected));
    assert!(!request.to_ascii_lowercase().contains("authorization:"));
    socket.write_all(response.as_bytes()).await?;
    Ok(())
}

// Inject two local listeners below the URL validation boundary. Production
// configuration rejects both the insecure accelerator and the insecure origin.
async fn routes() -> Result<(Route, TcpListener, TcpListener)> {
    let direct = TcpListener::bind("127.0.0.1:0").await?;
    let accelerated = TcpListener::bind("127.0.0.1:0").await?;
    let route = Route {
        direct: Url::parse(&format!("http://{}/", direct.local_addr()?))?,
        accelerated: Some(Url::parse(&format!(
            "http://{}/",
            accelerated.local_addr()?
        ))?),
        health: Arc::default(),
    };
    Ok((route, accelerated, direct))
}

#[tokio::test]
async fn read_retries_once_and_ambiguous_write_only_switches_the_next_request() -> Result<()> {
    let http = crate::http::Clients::direct().api();
    for write in [false, true] {
        let (route, accelerated, direct) = routes().await?;
        let path = "/hosts";
        let expected = if write { "POST /hosts " } else { "GET /hosts " };
        let service = async {
            reply(
                &accelerated,
                expected,
                "HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\n\r\n",
            )
            .await?;
            if write {
                assert!(
                    timeout(Duration::from_millis(100), direct.accept())
                        .await
                        .is_err()
                );
            } else {
                reply(
                    &direct,
                    expected,
                    "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
                )
                .await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let request = async {
            if write {
                let target = route.write(path)?;
                let result = http
                    .post(target.url.clone())
                    .send()
                    .await
                    .map_err(Into::into);
                assert!(route.finish_write(target, result).await.is_err());
            } else {
                let result = route.read(path, &|| Ok(()), |url| http.get(url)).await?;
                assert_eq!(result.status(), StatusCode::OK);
            }
            assert_eq!(route.write(path)?.url.origin(), route.direct.origin());
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(service, request)?;
    }
    Ok(())
}

#[tokio::test]
async fn lost_body_switches_the_receipt_route_without_replaying_the_write() -> Result<()> {
    let (route, accelerated, direct) = routes().await?;
    let http = crate::http::Clients::direct().api();
    let target = route.write("/hosts")?;
    let (service, result) = tokio::join!(
        reply(
            &accelerated,
            "POST /hosts ",
            "HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{"
        ),
        http.post(target.url.clone()).send(),
    );
    service?;
    let mut response = route
        .finish_write(target, result.map_err(Into::into))
        .await?;
    assert!(route.bounded(&mut response, 64).await.is_err());
    assert_eq!(route.write("/info")?.url.origin(), route.direct.origin());
    assert!(
        timeout(Duration::from_millis(100), direct.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn invalid_path_and_builder_leave_an_overdue_probe_available() -> Result<()> {
    let (route, _, _) = routes().await?;
    let http = crate::http::Clients::direct().api();
    let now = Instant::now();
    route
        .health
        .attempt(false, now)
        .unwrap()
        .failed(now - Duration::from_secs(5 * 60));
    assert!(route.target("/../info", true).is_err());
    let result = route
        .read("/info", &|| Ok(()), |url| {
            http.get(url).header("invalid header", "value")
        })
        .await;
    assert!(result.is_err_and(|e| {
        e.downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_builder)
    }));
    assert!(route.target("/info", true)?.attempt.is_some());
    assert!(route.write("/info")?.attempt.is_none());
    Ok(())
}

#[tokio::test]
async fn recovered_accelerator_accepts_writes_only_after_a_complete_read() -> Result<()> {
    let (route, accelerated, direct) = routes().await?;
    let http = crate::http::Clients::direct().api();
    let now = Instant::now();
    route
        .health
        .attempt(false, now)
        .unwrap()
        .failed(now - Duration::from_secs(5 * 60));
    let (mut probe, ()) = tokio::try_join!(
        route.read("/info", &|| Ok(()), |url| http.get(url)),
        reply(
            &accelerated,
            "GET /info ",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}"
        )
    )?;
    assert_eq!(route.chunk(&mut probe).await?.unwrap(), &b"{}"[..]);
    assert!(route.target("/info", true)?.attempt.is_none());
    assert_eq!(
        route.write("/hosts")?.url.port(),
        Some(direct.local_addr()?.port())
    );
    assert!(route.chunk(&mut probe).await?.is_none());
    let target = route.write("/hosts")?;
    let (service, response) = tokio::join!(
        reply(
            &accelerated,
            "POST /hosts ",
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"
        ),
        http.post(target.url.clone()).send(),
    );
    service?;
    assert!(
        route
            .finish_write(target, response.map_err(Into::into))
            .await?
            .status()
            .is_success()
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_a_pending_probe_releases_the_slot_without_a_new_deadline() -> Result<()> {
    let (route, accelerated, _) = routes().await?;
    let http = crate::http::Clients::direct().api();
    let now = Instant::now();
    route
        .health
        .attempt(false, now)
        .unwrap()
        .failed(now - Duration::from_secs(5 * 60));
    let pending = route.read("/info", &|| Ok(()), |url| http.get(url));
    tokio::select! {
        _ = pending => panic!("unexpected response"),
        socket = accelerated.accept() => {
            let (_socket, _) = socket?;
        }
        _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("missing probe"),
    }
    assert!(route.target("/info", true)?.attempt.is_some());
    Ok(())
}

#[tokio::test]
async fn stalled_chunk_changes_only_the_next_request_route() -> Result<()> {
    let (route, accelerated, direct) = routes().await?;
    let http = crate::http::Clients::direct().api();
    let service = async {
        let (mut socket, _) = accelerated.accept().await?;
        assert!(read_request(&mut socket).await.starts_with("GET /info "));
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{")
            .await?;
        Ok::<_, anyhow::Error>(socket)
    };
    let (mut reply, socket) = timeout(Duration::from_secs(3), async {
        tokio::try_join!(
            route.read("/info", &|| Ok(()), |url| http.get(url)),
            service
        )
    })
    .await??;
    assert_eq!(route.chunk(&mut reply).await?.unwrap(), &b"{"[..]);
    assert!(
        route
            .chunk_with_timeout(&mut reply, Duration::ZERO)
            .await
            .is_err()
    );
    assert_eq!(route.write("/info")?.url.origin(), route.direct.origin());
    assert!(
        timeout(Duration::from_millis(100), direct.accept())
            .await
            .is_err()
    );
    drop(socket);
    Ok(())
}

#[tokio::test]
async fn html_redirect_and_gateway_errors_fail_over_before_delivering_a_body() -> Result<()> {
    let http = crate::http::Clients::direct().api();
    for (status, headers, body) in [
        ("302 Found", "Location: /other\r\n", ""),
        ("502 Bad Gateway", "", ""),
        ("521 Origin Down", "", ""),
        (
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            "error",
        ),
        (
            "200 OK",
            "Content-Type: application/json\r\n",
            "\u{feff} \n<!DOCTYPE HTML>",
        ),
        ("413 Content Too Large", "", "<html>error"),
        ("503 Service Unavailable", "", "<html>error"),
    ] {
        let (route, accelerated, direct) = routes().await?;
        let raw = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let service = async {
            reply(&accelerated, "GET /info ", &raw).await?;
            reply(
                &direct,
                "GET /info ",
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
            )
            .await
        };
        let (mut response, ()) = tokio::try_join!(
            route.read("/info", &|| Ok(()), |url| http.get(url)),
            service
        )?;
        assert_eq!(route.bounded(&mut response, 64).await?, b"{}");
        assert!(route.health.using_direct());
    }
    Ok(())
}

#[tokio::test]
async fn dm_rejections_keep_their_status_and_body_on_the_selected_route() -> Result<()> {
    let http = crate::http::Clients::direct().api();
    for (status, reason) in [
        ("401 Unauthorized", "Unauthorized"),
        ("409 Conflict", "Conflict"),
        ("429 Too Many Requests", "RateLimited"),
        ("503 Service Unavailable", "Busy"),
        ("503 Service Unavailable", "Recovering"),
        ("413 Content Too Large", "UploadTooLarge"),
    ] {
        let (route, accelerated, _direct) = routes().await?;
        let body = serde_json::json!({"code": -1, "reason": reason}).to_string();
        let raw = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (mut response, ()) = timeout(Duration::from_secs(3), async {
            tokio::try_join!(
                route.read("/hosts", &|| Ok(()), |url| http.get(url)),
                reply(&accelerated, "GET /hosts ", &raw)
            )
        })
        .await??;
        assert_eq!(response.status().as_str(), &status[..3]);
        assert_eq!(route.bounded(&mut response, 1024).await?, body.as_bytes());
        assert!(!route.health.using_direct());
    }
    Ok(())
}

#[tokio::test]
async fn info_rejects_redirects_and_oversized_replies_without_credentials() -> Result<()> {
    for response in [
        "HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 65537\r\n\r\n",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/", listener.local_addr()?);
        let mut identity = account(&ServerApi::with_token(&url, "test"));
        identity.origin = url;
        let (result, request) = tokio::join!(
            timeout(Duration::from_secs(3), info(&identity)),
            reply(&listener, "GET /info ", response)
        );
        request?;
        assert!(result?.is_err());
        assert!(
            timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    }
    Ok(())
}

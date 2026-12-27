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
    identity.master_failed.store(true, Ordering::Relaxed);
    assert_ne!(first, fingerprint(route.active(), network));
    assert_eq!(route.active().as_str(), identity.origin);
    Ok(())
}

#[test]
fn canonical_origin_and_ticket_issuer_are_independent_of_acceleration() -> Result<()> {
    let mut identity = production();
    configure(&mut identity)?;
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
        route.url("/info")?.as_str(),
        "https://accelerator.example/info"
    );
    identity.master_failed.store(true, Ordering::Relaxed);
    assert_eq!(
        route.url("/info")?.as_str(),
        "https://primary.example:15566/info"
    );
    assert_eq!(identity.origin, "https://primary.example:15566/");
    for path in [
        "//other.example/info",
        "/../info",
        "/info?test",
        "/info#anchor",
    ] {
        assert!(route.url(path).is_err());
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
    assert!(configure(&mut identity).is_err());
    let mut identity = production();
    identity.server.switch_base("http://backup.example");
    assert!(configure(&mut identity).is_err());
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
        failed: Arc::default(),
    };
    Ok((route, accelerated, direct))
}

#[tokio::test]
async fn read_retries_once_and_ambiguous_write_only_switches_the_next_request() -> Result<()> {
    let http = client(false).build()?;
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
                let url = route.url(path)?;
                let result = http.post(url.clone()).send().await.map_err(Into::into);
                assert_eq!(
                    route.finish_write(&url, result)?.status(),
                    StatusCode::GATEWAY_TIMEOUT
                );
            } else {
                let result = route.read(path, &|| Ok(()), |url| http.get(url)).await?;
                assert_eq!(result.status(), StatusCode::OK);
            }
            assert_eq!(route.url(path)?.origin(), route.direct.origin());
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(service, request)?;
    }
    Ok(())
}

#[tokio::test]
async fn lost_body_switches_the_receipt_route_without_replaying_the_write() -> Result<()> {
    let (route, accelerated, direct) = routes().await?;
    let http = client(false).build()?;
    let url = route.url("/hosts")?;
    let (service, result) = tokio::join!(
        reply(
            &accelerated,
            "POST /hosts ",
            "HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{"
        ),
        http.post(url.clone()).send(),
    );
    service?;
    let mut response = route.finish_write(&url, result.map_err(Into::into))?;
    assert!(route.bounded(&mut response, 64).await.is_err());
    assert_eq!(route.url("/info")?.origin(), route.direct.origin());
    assert!(
        timeout(Duration::from_millis(100), direct.accept())
            .await
            .is_err()
    );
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
        configure(&mut identity)?;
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

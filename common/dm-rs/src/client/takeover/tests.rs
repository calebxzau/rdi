use super::*;
use crate::{
    client::{cache::CachePaths, transfer::Sample},
    wire::{Manifest, Records},
};
use std::collections::VecDeque;

struct Script {
    environment: Option<String>,
    requests: VecDeque<(Method, String, Value, Value)>,
    rtt: Option<Duration>,
    put_rtt: Option<Duration>,
}

impl Script {
    fn new() -> Self {
        Self {
            environment: Some("environment".into()),
            requests: VecDeque::new(),
            rtt: None,
            put_rtt: None,
        }
    }

    fn expect(&mut self, method: Method, path: impl Into<String>, body: Value, result: Value) {
        self.requests.push_back((method, path.into(), body, result));
    }

    fn report(&mut self, candidate: Candidate, mut metrics: Value) {
        self.expect(Method::Get, "/info", Value::Null, json!({"code":0}));
        metrics["rttMs"] = json!(40);
        self.candidate_put(candidate, metrics);
    }

    fn candidate_put(&mut self, candidate: Candidate, metrics: Value) {
        self.expect(
            Method::Put,
            format!("/hosts/{}/candidates/{}", candidate.host, candidate.id),
            metrics,
            json!({"code":0}),
        );
    }
}

impl Transport for Script {
    fn send(&mut self, request: Request<'_>, check: &dyn Fn() -> Result<()>) -> Result<Value> {
        check()?;
        let (method, path, body, result) =
            self.requests.pop_front().expect("unexpected DM request");
        assert_eq!(request.method, method);
        assert_eq!(request.path, path);
        assert_eq!(request.authenticated, path != "/info");
        self.rtt = match method {
            Method::Get => Some(Duration::from_millis(40)),
            Method::Put => self.put_rtt,
            _ => None,
        };
        match request.body {
            Body::Json(json) if path.contains("/candidates/") => {
                let mut metrics = json.clone();
                if body["uploadBps"] == "measured" {
                    assert!(metrics["uploadBps"].as_u64().unwrap() > 0);
                    metrics["uploadBps"] = json!("measured");
                }
                assert_eq!(metrics, body);
            }
            Body::Json(json) => assert_eq!(*json, body),
            Body::Empty => assert_eq!(body, Value::Null),
            Body::Probe(bytes) => {
                assert_eq!(request.timeout, Duration::from_secs(60));
                assert_eq!(body, json!(bytes));
            }
        }
        Ok(result)
    }

    fn environment(&self) -> Option<String> {
        self.environment.clone()
    }

    fn last_rtt(&self, _: Duration) -> Option<Duration> {
        self.rtt
    }
}

#[test]
fn candidate_claim_and_lease_are_bound_to_one_host() -> Result<()> {
    let host = Uuid::now_v7();
    assert!(Candidate::new(host, false).is_err());
    let id = Uuid::now_v7();
    assert_eq!(Candidate::from_id(host, id)?.id(), id);
    assert!(Candidate::from_id(host, Uuid::nil()).is_err());
    assert!(Candidate::from_id(Uuid::nil(), id).is_err());
    let candidate = Candidate::new(host, true)?;
    let claim = Uuid::now_v7();
    let version = Version {
        sequence: 3,
        cycle: Uuid::now_v7(),
        digest: [3; 20],
    };
    let mut transport = Script::new();
    let path = format!("/hosts/{host}/takeover");
    let body = json!({"candidateId":candidate.id(), "completed": version});
    for data in [
        json!({"outcome":"Pending","retryAfterMs":3000}),
        json!({"outcome":"Granted","leaseMs":30000,"claimId":claim}),
    ] {
        transport.expect(
            Method::Post,
            &path,
            body.clone(),
            json!({"code":0,"data":data}),
        );
    }
    let check = || Ok(());
    let Decision::Pending(delay) = candidate.claim(&mut transport, Some(version), &check)? else {
        panic!("pending")
    };
    assert_eq!(delay, Duration::from_millis(3100));
    let Decision::Granted(mut lease) = candidate.claim(&mut transport, Some(version), &check)?
    else {
        panic!("granted")
    };
    assert_eq!(lease.claim_id(), claim);
    assert_eq!(lease.candidate_id(), candidate.id());
    assert!(lease.renew_in() <= Duration::from_secs(10));
    let path = format!("{path}/{claim}");
    transport.expect(
        Method::Put,
        &path,
        Value::Null,
        json!({"code":0,"data":{"leaseMs":30000}}),
    );
    lease.renew(&mut transport, &check)?;
    lease.active()?;
    transport.expect(
        Method::Put,
        &path,
        Value::Null,
        json!({"code":1,"data":{"reason":"ClaimLost"}}),
    );
    assert!(
        lease
            .renew(&mut transport, &check)
            .unwrap_err()
            .is::<Rejected>()
    );
    assert!(lease.active().is_err());
    assert!(lease.renew(&mut transport, &check).is_err());
    transport.expect(Method::Delete, &path, Value::Null, json!({"code":0}));
    lease.release(&mut transport)?;
    assert!(transport.requests.is_empty());
    Ok(())
}

#[test]
fn other_winner_requires_an_online_port_or_a_fresh_election() -> Result<()> {
    let host = Uuid::now_v7();
    let candidate = Candidate::new(host, true)?;
    let mut transport = Script::new();
    let path = format!("/hosts/{host}");
    transport.expect(
        Method::Post,
        format!("{path}/takeover"),
        json!({"candidateId":candidate.id()}),
        json!({"code":0,"data":{"outcome":"Claimed","retryAfterMs":2000}}),
    );
    let Decision::WaitForHost(wait) = candidate.claim(&mut transport, None, &|| Ok(()))? else {
        panic!("claimed")
    };
    for (state, takeover, port, expected) in [
        ("Offline", Some("Claimed"), None, Next::PollAfter(HOST_POLL)),
        ("Leaving", None, None, Next::PollAfter(HOST_POLL)),
        ("Unavailable", None, None, Next::PollAfter(HOST_POLL)),
        ("Online", None, Some(0), Next::PollAfter(HOST_POLL)),
        ("Online", None, Some(22123), Next::Reconnect),
        ("Offline", None, None, Next::ClaimAgain),
    ] {
        transport.expect(
            Method::Get,
            &path,
            Value::Null,
            json!({"code":0,"data":{"id":host,"state":state,"takeover":takeover,"gamePort":port}}),
        );
        assert_eq!(wait.poll(&mut transport, &|| Ok(()))?, expected);
    }
    transport.expect(
        Method::Post,
        format!("{path}/takeover"),
        json!({"candidateId":candidate.id()}),
        json!({"code":1,"data":{"reason":"HostOnline"}}),
    );
    assert!(matches!(
        candidate.claim(&mut transport, None, &|| Ok(()))?,
        Decision::Reconnect
    ));
    let wait = candidate.wait_for_host();
    transport.expect(
        Method::Get,
        path,
        Value::Null,
        json!({"code":0,"data":{"id":host,"state":"Online","gamePort":22123}}),
    );
    assert_eq!(wait.poll(&mut transport, &|| Ok(()))?, Next::Reconnect);
    assert!(transport.requests.is_empty());
    Ok(())
}

#[test]
fn claim_retries_only_transient_presence_changes() -> Result<()> {
    let host = Uuid::now_v7();
    let candidate = Candidate::new(host, true)?;
    let mut transport = Script::new();
    for reason in ["HostLeaving", "GatewayUnavailable", "MembershipRevoked"] {
        transport.expect(
            Method::Post,
            format!("/hosts/{host}/takeover"),
            json!({"candidateId":candidate.id()}),
            json!({"code":1,"data":{"reason":reason}}),
        );
    }
    for _ in 0..2 {
        assert!(matches!(
            candidate.claim(&mut transport, None, &|| Ok(()))?,
            Decision::Pending(delay) if delay == Duration::from_secs(1)
        ));
    }
    let error = candidate
        .claim(&mut transport, None, &|| Ok(()))
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<Rejected>().unwrap().reason,
        "MembershipRevoked"
    );
    assert!(transport.requests.is_empty());
    Ok(())
}

#[test]
fn losing_candidate_rejoins_only_after_the_winner_has_a_game_port() -> Result<()> {
    let host = Uuid::now_v7();
    let winner = Candidate::new(host, true)?;
    let loser = Candidate::new(host, true)?;
    let claim = Uuid::now_v7();
    let mut transport = Script::new();
    let path = format!("/hosts/{host}");
    for (candidate, result) in [
        (
            winner,
            json!({"outcome":"Granted","leaseMs":30000,"claimId":claim}),
        ),
        (loser, json!({"outcome":"Claimed","retryAfterMs":1000})),
    ] {
        transport.expect(
            Method::Post,
            format!("{path}/takeover"),
            json!({"candidateId":candidate.id()}),
            json!({"code":0,"data":result}),
        );
    }
    let check = || Ok(());
    let Decision::Granted(lease) = winner.claim(&mut transport, None, &check)? else {
        panic!("no winner")
    };
    let Decision::WaitForHost(wait) = loser.claim(&mut transport, None, &check)? else {
        panic!("loser must wait")
    };
    assert_eq!(lease.claim_id(), claim);
    for (port, expected) in [
        (None, Next::PollAfter(HOST_POLL)),
        (Some(25565), Next::Reconnect),
    ] {
        transport.expect(
            Method::Get,
            &path,
            Value::Null,
            json!({"code":0,"data":{"id":host,"state":"Online","gamePort":port}}),
        );
        assert_eq!(wait.poll(&mut transport, &check)?, expected);
    }
    assert!(transport.requests.is_empty());
    Ok(())
}

fn game_metrics() -> GameMetrics {
    GameMetrics {
        startup_ms: Some(7400),
        max_memory_bytes: 8 << 30,
        cpu_cores: 8,
        registry_fingerprint: "a".repeat(40),
    }
}

#[test]
fn reports_use_one_probe_and_only_real_download_samples() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Uuid::now_v7();
    let paths = CachePaths::new(dir.path(), "http://127.0.0.1:15566/", Uuid::now_v7(), host)?;
    // The game reports its candidacy before the first visitor prefetch.
    assert!(!paths.dm().exists());
    let candidate = Candidate::new(host, true)?;
    let game = game_metrics();
    let mut reporter = Reporter::new(candidate, paths.clone(), game.clone())?;
    let mut script = Script::new();
    let mut metrics = serde_json::to_value(&game)?;
    metrics["uploadBps"] = json!("measured");
    script.expect(
        Method::Post,
        "/speedtest/upload",
        json!(512 * 1024),
        json!({"code":0,"data":{"bytes":512*1024}}),
    );
    script.report(candidate, metrics.clone());
    let report = reporter.report(&mut script, &|| Ok(()))?;
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert!(
        !paths.root().exists(),
        "a probe should not open a world pool"
    );
    assert_eq!(report.next_after, Duration::from_secs(300));
    let mut sample = Sample {
        manifest: Manifest {
            host,
            sequence: 1,
            cycle: Uuid::now_v7(),
            records: Records::default(),
        },
        poll: Duration::from_secs(180),
        received_bytes: 0,
        download_bps: Some(200_000),
        cleanup_error: None,
    };
    reporter.observe(&sample)?;
    sample.download_bps = None;
    reporter.observe(&sample)?;
    metrics["downloadBps"] = json!(200_000);
    script.report(candidate, metrics);
    let next = reporter.report(&mut script, &|| Ok(()))?;
    assert_eq!(next.metrics["uploadBps"], report.metrics["uploadBps"]);
    let other = Candidate::new(host, true)?;
    let mut reporter = Reporter::new(other, paths.clone(), game.clone())?;
    let mut metrics = serde_json::to_value(&game)?;
    metrics["uploadBps"] = report.metrics["uploadBps"].clone();
    script.report(other, metrics);
    reporter.report(&mut script, &|| Ok(()))?;

    record_upload(
        &paths,
        "environment",
        512 * 1024 - 1,
        Duration::from_secs(1),
        &|| Ok(()),
    )?;
    record_upload(
        &paths,
        "environment",
        512 * 1024,
        Duration::from_millis(99),
        &|| Ok(()),
    )?;
    record_upload(
        &paths,
        "environment",
        512 * 1024,
        Duration::from_millis(100),
        &|| Ok(()),
    )?;
    let mut reporter = Reporter::new(other, paths, game.clone())?;
    let mut metrics = serde_json::to_value(&game)?;
    metrics["uploadBps"] = json!(512 * 1024 * 10);
    script.report(other, metrics);
    reporter.report(&mut script, &|| Ok(()))?;
    assert!(script.requests.is_empty());
    Ok(())
}

#[test]
fn manual_registration_uses_only_valid_cached_uploads() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Uuid::now_v7();
    let paths = CachePaths::new(dir.path(), "http://127.0.0.1:15566/", Uuid::now_v7(), host)?;
    let candidate = Candidate::new(host, true)?;
    let game = game_metrics();
    let mut reporter = Reporter::new(candidate, paths.clone(), game.clone())?;
    let mut script = Script::new();
    let check = || Ok(());
    let mut metrics = serde_json::to_value(&game)?;
    script.candidate_put(candidate, metrics.clone());
    reporter.report_cached(&mut script, &check)?;
    record_upload(
        &paths,
        "environment",
        512 * 1024,
        Duration::from_secs(1),
        &check,
    )?;
    metrics["uploadBps"] = json!(512 * 1024);
    script.candidate_put(candidate, metrics.clone());
    reporter.report_cached(&mut script, &check)?;
    script.environment = Some("changed".into());
    script.candidate_put(candidate, serde_json::to_value(&game)?);
    reporter.report_cached(&mut script, &check)?;
    assert!(script.requests.is_empty());
    Ok(())
}

#[test]
fn online_reports_reuse_a_fast_put_but_remeasure_after_delays_or_route_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Uuid::now_v7();
    let paths = CachePaths::new(dir.path(), "http://127.0.0.1:15566/", Uuid::now_v7(), host)?;
    let candidate = Candidate::new(host, true)?;
    let game = game_metrics();
    let mut reporter = Reporter::new(candidate, paths.clone(), game.clone())?;
    let mut script = Script::new();
    let check = || Ok(());
    let mut metrics = serde_json::to_value(&game)?;
    record_upload(
        &paths,
        "environment",
        512 * 1024,
        Duration::from_secs(1),
        &check,
    )?;
    metrics["uploadBps"] = json!(512 * 1024);
    script.put_rtt = Some(Duration::from_millis(35));
    script.report(candidate, metrics.clone());
    reporter.report(&mut script, &check)?;
    record_upload(
        &paths,
        "environment",
        512 * 1024,
        Duration::from_millis(500),
        &check,
    )?;
    metrics["uploadBps"] = json!(1024 * 1024);
    let mut reused = metrics.clone();
    reused["rttMs"] = json!(35);
    script.put_rtt = Some(Duration::from_millis(300));
    script.candidate_put(candidate, reused);
    reporter.report(&mut script, &check)?;
    script.put_rtt = Some(Duration::from_millis(20));
    script.report(candidate, metrics.clone());
    reporter.report(&mut script, &check)?;
    script.environment = Some("changed".into());
    record_upload(
        &paths,
        "changed",
        512 * 1024,
        Duration::from_millis(500),
        &check,
    )?;
    script.report(candidate, metrics);
    reporter.report(&mut script, &check)?;
    assert!(script.requests.is_empty());
    Ok(())
}

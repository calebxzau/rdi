use super::*;
use crate::wire::{Delta, File, Manifest, Object, Records, Upload};
use serde_json::json;
use std::collections::VecDeque;

struct Script {
    calls: VecDeque<(
        Method,
        String,
        Auth,
        Option<Digest20>,
        Vec<u8>,
        Result<Response, Failure>,
    )>,
}

impl Transport for Script {
    fn send(
        &mut self,
        request: Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Response, Failure> {
        check().map_err(Failure::Unknown)?;
        let (method, path, auth, sha, frozen, result) =
            self.calls.pop_front().expect("unexpected request");
        assert_eq!(request.method, method);
        assert_eq!(request.path, path);
        assert_eq!(request.auth, auth);
        assert_eq!(request.upload_sha1, sha);
        let headers = request.headers();
        if let Auth::Session(id) = auth {
            assert!(headers.contains(&("X-DM-Session", id.to_string())));
        }
        if let Some(sha) = sha {
            assert!(headers.contains(&("X-DM-Upload-Sha1", hex::encode(sha))));
        }
        if let Body::Binary { stream, len } = request.body {
            assert_eq!(len, frozen.len() as u64);
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, frozen);
            assert!(headers.contains(&("Content-Type", "application/octet-stream".into())));
        } else {
            assert!(frozen.is_empty());
        }
        result
    }
}

fn response(body: Value) -> Result<Response, Failure> {
    Ok(Response {
        status: 200,
        body: json!({"code":0,"data": body}),
        retry_after: None,
    })
}

fn session() -> Session {
    Session {
        host: Uuid::now_v7(),
        session: Uuid::now_v7(),
        account: Uuid::now_v7(),
    }
}

fn manifest(session: Session, sequence: u32, bytes: &[u8]) -> Result<Manifest> {
    let mut records = Records::default();
    records
        .files
        .insert("level.dat".into(), File::Nbt(Object::of(bytes)?));
    Ok(Manifest {
        host: session.host,
        sequence,
        cycle: Uuid::now_v7(),
        records,
    })
}

#[test]
fn creation_receipt_and_frozen_bytes_stay_bound_to_launch_account() -> Result<()> {
    let session = session();
    let mut manifest = manifest(session, 1, b"first")?;
    let version = manifest.version()?;
    manifest.host = Uuid::nil();
    let meta = serde_json::to_vec(&json!({
        "createRequestId":Uuid::now_v7(), "hostPlayerId":session.account, "modpackId":Uuid::now_v7(),
        "name":"DM", "packVer":"1.0", "modFingerprint":{}, "capturedAtMs":1234
    }))?;
    let mut bytes = Vec::new();
    Envelope::Initial { meta, manifest }.encode(&mut bytes, None, |_| Ok(b"first".to_vec()))?;
    let mut script = Script {
        calls: VecDeque::new(),
    };
    assert!(
        create(
            &mut script,
            Uuid::now_v7(),
            &mut bytes.as_slice(),
            bytes.len() as u64,
            &|| Ok(())
        )
        .is_err()
    );
    script.calls.push_back((
        Method::Post,
        "/hosts".into(),
        Auth::Api(session.account),
        None,
        bytes.clone(),
        response(json!({"id":session.host,"version":version})),
    ));
    let created = create(
        &mut script,
        session.account,
        &mut bytes.as_slice(),
        bytes.len() as u64,
        &|| Ok(()),
    )?;
    assert_eq!(
        created,
        Created {
            host: session.host,
            version
        }
    );
    assert!(script.calls.is_empty());
    Ok(())
}

#[test]
fn upload_timeout_does_not_replay_and_status_preserves_full_receipt() -> Result<()> {
    let session = session();
    let base = manifest(session, 1, b"first")?;
    let target = manifest(session, 2, b"next")?;
    let version = target.version()?;
    let delta = Delta {
        host: session.host,
        base: base.version()?,
        target: version,
        records: target.records,
    };
    let info = Upload {
        session: session.session,
        player: session.account,
        captured_at: 20,
        mods: Vec::new(),
    };
    let mut bytes = Vec::new();
    let sha1 =
        Envelope::Upload(info, delta).encode(&mut bytes, Some(&base), |_| Ok(b"next".to_vec()))?;
    let auth = Auth::Session(session.session);
    let path = format!("/hosts/{}", session.host);
    let mut script = Script {
        calls: VecDeque::new(),
    };
    let stale = Session {
        session: Uuid::now_v7(),
        ..session
    };
    assert!(
        upload(
            &mut script,
            stale,
            &mut bytes.as_slice(),
            bytes.len() as u64,
            sha1,
            version,
            &|| Ok(())
        )
        .is_err()
    );
    script.calls.push_back((
        Method::Post,
        format!("{path}/world-checkpoint/upload"),
        auth,
        Some(sha1),
        bytes.clone(),
        Err(Failure::Unknown(anyhow::anyhow!("timeout"))),
    ));
    let out = upload(
        &mut script,
        session,
        &mut bytes.as_slice(),
        bytes.len() as u64,
        sha1,
        version,
        &|| Ok(()),
    );
    assert!(matches!(out, Err(Failure::Unknown(_))));
    assert!(script.calls.is_empty());

    script.calls.push_back((
        Method::Get,
        format!("{path}/world-checkpoint/status"),
        auth,
        None,
        Vec::new(),
        response(json!({"version":version,"uploadSha1":hex::encode(sha1)})),
    ));
    assert_eq!(
        status(&mut script, session, &|| Ok(()))?,
        Receipt {
            version,
            upload_sha1: Some(sha1)
        }
    );
    let wrong = Version {
        cycle: Uuid::now_v7(),
        ..version
    };
    script.calls.push_back((
        Method::Post,
        format!("{path}/world-checkpoint/upload"),
        auth,
        Some(sha1),
        bytes.clone(),
        response(json!(wrong)),
    ));
    assert!(matches!(
        upload(
            &mut script,
            session,
            &mut bytes.as_slice(),
            bytes.len() as u64,
            sha1,
            version,
            &|| Ok(())
        ),
        Err(Failure::Unknown(_))
    ));
    assert!(script.calls.is_empty());
    Ok(())
}

#[test]
fn leaving_distinguishes_busy_permanent_and_unknown_outcomes() -> Result<()> {
    let session = session();
    let mut script = Script {
        calls: VecDeque::new(),
    };
    for (status, reason) in [
        (503, "Busy"),
        (503, "Recovering"),
        (409, "SessionUnavailable"),
        (504, "Timeout"),
    ] {
        script.calls.push_back((
            Method::Post,
            format!("/hosts/{}/leaving", session.host),
            Auth::Session(session.session),
            None,
            Vec::new(),
            Ok(Response {
                status,
                body: json!({"code":-1,"reason":reason}),
                retry_after: Some(Duration::from_secs(3)),
            }),
        ));
    }
    assert!(matches!(
        leaving(&mut script, session, &|| Ok(())),
        Err(Failure::Retryable { .. })
    ));
    assert!(matches!(
        leaving(&mut script, session, &|| Ok(())),
        Err(Failure::Unknown(_))
    ));
    assert_eq!(
        leaving(&mut script, session, &|| Ok(()))
            .unwrap_err()
            .reason(),
        Some("SessionUnavailable")
    );
    assert!(matches!(
        leaving(&mut script, session, &|| Ok(())),
        Err(Failure::Unknown(_))
    ));
    assert!(script.calls.is_empty());
    Ok(())
}

#[test]
fn only_boolean_true_enables_upload_dictionary() -> Result<()> {
    let session = session();
    let version = manifest(session, 1, b"old")?.version()?;
    let mut script = Script {
        calls: VecDeque::new(),
    };
    for (capability, expected) in [
        (None, false),
        (Some(json!(false)), false),
        (Some(json!("true")), false),
        (Some(json!(true)), true),
    ] {
        let mut data = json!({"version": version});
        if let Some(value) = capability {
            data["uploadDictionary"] = value;
        }
        script.calls.push_back((
            Method::Get,
            format!("/hosts/{}/world-checkpoint/status", session.host),
            Auth::Session(session.session),
            None,
            vec![],
            response(data),
        ));
        let (receipt, dictionary) = status_with_capabilities(&mut script, session, &|| Ok(()))?;
        assert_eq!(receipt.version, version);
        assert_eq!(dictionary, expected);
    }
    Ok(())
}

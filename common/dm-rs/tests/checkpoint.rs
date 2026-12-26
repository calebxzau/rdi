#![cfg(feature = "client")]

use std::{collections::HashMap, fs, io::Write, path::Path};

use anyhow::{Context, Result, bail};
use flate2::{Compression, write::GzEncoder};
use rdi_dm::{
    client::{
        ObjectSource,
        builder::{Input, Sealed},
        cache::{SessionState, WorldPool},
        create::Creation,
        layout::{WorldLayout, materialize},
        remote::{self, Auth, Body, Failure, Method, Request, Response, Session, Transport},
        staging::Capture,
        submit::{self, Reconciled},
    },
    wire::{Digest20, Envelope, Key, Manifest, Object, StreamType, Upload},
};
use serde_json::json;
use sha1::{Digest, Sha1};
use uuid::Uuid;

struct Master {
    session: Session,
    current: Option<Manifest>,
    objects: HashMap<Key, Vec<u8>>,
    uploaded: Option<Digest20>,
    status_queries: usize,
}

impl Transport for Master {
    fn send(
        &mut self,
        request: Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Response, Failure> {
        check().map_err(Failure::Unknown)?;
        let route = format!("/hosts/{}/world-checkpoint", self.session.host);
        let data = match (request.method, request.body) {
            (Method::Post, Body::Binary { stream, len }) if request.path == "/hosts" => {
                assert_eq!(request.auth, Auth::Api(self.session.account));
                assert!(self.current.is_none());
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes.len() as u64, len);
                let initial = Envelope::decode(
                    bytes.as_slice(),
                    StreamType::Initial,
                    None,
                    |_| bail!("unexpected base lookup"),
                    |key, raw| {
                        self.objects.insert(key, raw.to_vec());
                        Ok(())
                    },
                )
                .unwrap();
                let Envelope::Initial { mut manifest, .. } = initial else {
                    unreachable!()
                };
                manifest.host = self.session.host;
                let version = manifest.version().unwrap();
                self.current = Some(manifest);
                json!({"id": self.session.host, "version": version})
            }
            (Method::Post, Body::Binary { stream, len }) => {
                assert_eq!(request.path, format!("{route}/upload"));
                assert_eq!(request.auth, Auth::Session(self.session.session));
                assert!(self.uploaded.is_none(), "duplicate checkpoint POST");
                let digest = request.upload_sha1.unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes.len() as u64, len);
                let base = self.current.as_ref().unwrap();
                let mut changes = HashMap::new();
                let upload = Envelope::decode(
                    bytes.as_slice(),
                    StreamType::Upload(digest),
                    Some(base),
                    |key| Ok(self.objects[&key].clone()),
                    |key, raw| {
                        changes.insert(key, raw.to_vec());
                        Ok(())
                    },
                )
                .unwrap();
                let Envelope::Upload(info, delta) = upload else {
                    unreachable!()
                };
                assert_eq!(info.player, self.session.account);
                assert_eq!(info.session, self.session.session);
                self.current = Some(delta.apply(base).unwrap());
                self.objects.extend(changes);
                self.uploaded = Some(digest);
                return Err(Failure::Unknown(anyhow::anyhow!("lost reply after commit")));
            }
            (Method::Get, Body::Empty) => {
                assert_eq!(request.path, format!("{route}/status"));
                assert_eq!(request.auth, Auth::Session(self.session.session));
                self.status_queries += 1;
                json!({
                    "version": self.current.as_ref().unwrap().version().unwrap(),
                    "uploadSha1": self.uploaded.map(hex::encode)
                })
            }
            _ => panic!("unexpected DM request"),
        };
        Ok(Response {
            status: 200,
            body: json!({"code": 0, "data": data}),
            retry_after: None,
        })
    }
}

fn freeze(
    parent: &Path,
    base: Option<&Manifest>,
    input: Input<'_>,
    value: &[u8],
) -> Result<Sealed> {
    let operation = Uuid::now_v7();
    let mut capture = Capture::new(parent, operation, base)?;
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(b"\x0a\x00\x00\x0a\x00\x04Data\x00\x00")?;
    let level = gzip.finish()?;
    fs::write(capture.incoming().join("0.bin"), &level)?;
    fs::write(capture.incoming().join("1.bin"), value)?;
    let batch = serde_json::to_vec(&json!({
        "operationId": operation,
        "sequence": 0,
        "entries": [
            {"type": "nbt", "path": "level.dat", "file": "0.bin", "length": level.len(), "sha1": hex::encode(Sha1::digest(&level))},
            {"type": "raw", "path": "data/marker", "file": "1.bin", "length": value.len(), "sha1": hex::encode(Sha1::digest(value))}
        ]
    }))?;
    fs::write(capture.incoming().join("0.ready"), &batch)?;
    capture.accept(&batch, || Ok(()))?;
    let seal = serde_json::to_vec(&json!({
        "operationId": operation, "batchCount": 1,
        "expectedBase": base.map(Manifest::version).transpose()?,
        "files": ["level.dat", "data/marker"], "slots": []
    }))?;
    capture.seal(&seal, input, || Ok(()))
}

#[test]
fn lost_upload_receipt_is_settled_once_after_reopening_the_pool() -> Result<()> {
    let game = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
    let session = Session {
        account: Uuid::now_v7(),
        host: Uuid::now_v7(),
        session: Uuid::now_v7(),
    };
    let mut master = Master {
        session,
        current: None,
        objects: HashMap::new(),
        uploaded: None,
        status_queries: 0,
    };
    let initial = freeze(
        game.path(),
        None,
        Input::Initial {
            meta: serde_json::to_vec(&json!({
                "createRequestId": Uuid::now_v7(), "hostPlayerId": session.account,
                "modpackId": Uuid::now_v7(), "name": "checkpoint", "packVer": "1",
                "modFingerprint": {}, "capturedAtMs": 1700000000000u64
            }))?,
        },
        b"before",
    )?;
    let mut creation = Creation::stage(
        game.path(),
        "http://127.0.0.1:1/",
        session.account,
        &initial,
        || false,
    )?;
    drop(initial);
    let mut body = creation.open_body()?;
    let len = body.metadata()?.len();
    let created = remote::create(&mut master, session.account, &mut body, len, &|| Ok(()))?;
    drop(body);
    creation.accept(created)?;
    let paths = creation.paths(game.path())?;
    let pool = WorldPool::open(paths.clone(), || false)?;
    let base = creation.publish(&pool, created.version, true)?;
    drop(creation);
    fs::create_dir_all(paths.hosting())?;
    let world = materialize(
        WorldLayout::Anvil1211,
        &base,
        pool.store(),
        paths.hosting(),
        || pool.active(),
    )?;
    fs::rename(world.path(), paths.hosting().join("world"))?;
    let marker_file = paths.hosting().join("world/data/marker");
    assert_eq!(fs::read(&marker_file)?, b"before");
    submit::open(&pool, created.version)?;
    let registration = submit::registration_base(&pool, created.version)?;
    let ready = submit::ready(&pool, session, registration)?;
    fs::write(&marker_file, b"after")?;
    let checkpoint = freeze(
        game.path(),
        Some(&base),
        Input::Upload {
            base: &base,
            source: &pool,
            info: Upload {
                session: session.session,
                player: session.account,
                captured_at: 1700000060000,
                mods: b"{}".to_vec(),
            },
        },
        &fs::read(&marker_file)?,
    )?;
    let target = checkpoint.target().clone();
    let digest = checkpoint.digest();
    submit::stage(&pool, &checkpoint, false)?;
    drop(checkpoint);
    let status = remote::status(&mut master, session, &|| pool.active())?;
    let Reconciled::Upload(request) = ready.reconcile(status, false)? else {
        bail!("missing checkpoint submission")
    };
    let mut body = request.open_body()?;
    let len = body.metadata()?.len();
    let result = remote::upload(
        &mut master,
        request.session(),
        &mut body,
        len,
        request.sha1(),
        request.target(),
        &|| pool.active(),
    );
    assert!(matches!(result, Err(Failure::Unknown(_))));
    assert_eq!(master.current.as_ref(), Some(&target));
    assert_eq!(master.uploaded, Some(digest));
    assert_eq!(pool.current(true)?, Some(base.clone()));
    drop(body);
    drop(pool);

    // Reopen the local journal while the previously registered session is still valid.
    let pool = WorldPool::open(paths.clone(), || false)?;
    let meta = pool
        .read_session_meta()?
        .context("missing reopened session")?;
    assert_eq!(meta.last_confirmed, created.version);
    let pending = meta.pending_upload.context("missing pending upload")?;
    assert_eq!(pending.sha1, digest);
    assert_eq!(pending.target, target.version()?);
    let ready = submit::ready(&pool, session, registration)?;
    let receipt = remote::status(&mut master, session, &|| pool.active())?;
    assert!(matches!(
        ready.reconcile(receipt, false)?,
        Reconciled::Confirmed(version) if version == target.version()?
    ));
    assert_eq!(master.status_queries, 2);
    drop(pool);

    let pool = WorldPool::open(paths.clone(), || false)?;
    let meta = pool
        .read_session_meta()?
        .context("missing confirmed session")?;
    assert_eq!(meta.state, SessionState::Hosting);
    assert_eq!(meta.last_confirmed, target.version()?);
    assert!(meta.pending_upload.is_none());
    assert!(!paths.hosting().join("pending-upload").try_exists()?);
    assert_eq!(pool.current(true)?, Some(target.clone()));
    let marker = Key(rdi_dm::wire::Kind::Raw, Object::of(b"after")?);
    assert_eq!(pool.get(marker)?, master.objects[&marker]);
    assert_eq!(pool.get(marker)?, fs::read(marker_file)?);
    Ok(())
}

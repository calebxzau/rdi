use super::{id, random_bytes};
use anyhow::{Result, bail};
use rdi_dm::client::{
    ObjectSource,
    builder::Input,
    cache::{CachePaths, WorldPool},
    remote::{self, Session, Transport},
    staging::Capture,
    submit::{self, Reconciled},
};
use rdi_dm::wire::*;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::fs;
use std::io::Read;

struct Status(Value);

impl Transport for Status {
    fn send(
        &mut self,
        req: remote::Request<'_>,
        _: &dyn Fn() -> Result<()>,
    ) -> Result<remote::Response, remote::Failure> {
        assert!(req.path.ends_with("/world-checkpoint/status"));
        Ok(remote::Response {
            status: 200,
            body: json!({"code": 0, "data": self.0}),
            retry_after: None,
        })
    }
}

fn check_retry(enabled: bool, renew: bool) -> Result<()> {
    let game = tempfile::tempdir()?;
    let paths = CachePaths::new(game.path(), "http://127.0.0.1:15566/", id(1), id(2))?;
    let pool = WorldPool::open(paths.clone(), || false)?;
    let group = Group {
        dimension: String::new(),
        x: 0,
        z: 0,
        folder: 0,
    };
    let mut chunk = b"\x0a\x00\x00\x07\x00\x01x\x00\x01\x00\x00".to_vec();
    chunk.extend(random_bytes(65536));
    chunk.push(0);
    let obj = Object::of(&chunk)?;
    let base = Manifest {
        host: id(2),
        sequence: 1,
        cycle: id(3),
        records: Records {
            groups: [(group, [(0, Chunk::Put(obj, 1))].into())].into(),
            files: Default::default(),
        },
    };
    pool.put(Key(Kind::Terrain, obj), &chunk, None)?;
    pool.publish(&base)?;
    fs::create_dir_all(paths.hosting().join("world"))?;
    let version = base.version()?;
    submit::open(&pool, version)?;
    let session = Session {
        account: id(1),
        host: id(2),
        session: id(4),
    };
    let mut old = Status(json!({"version":version}));
    let (_, supported) = remote::status_with_capabilities(&mut old, session, &|| Ok(()))?;
    assert!(!supported);
    let mut invalid = Status(json!({"version":version,"uploadDictionary":"true"}));
    let (_, supported) = remote::status_with_capabilities(&mut invalid, session, &|| Ok(()))?;
    assert!(!supported);
    let mut modern = Status(json!({"version":version,"uploadDictionary":enabled}));
    let (receipt, supported) = remote::status_with_capabilities(&mut modern, session, &|| Ok(()))?;
    assert_eq!(supported, enabled);
    chunk[400] ^= 1;
    let mut capture = Capture::new(game.path(), id(5), Some(&base))?;
    fs::write(capture.incoming().join("0.bin"), &chunk)?;
    let slot = json!({"dimension":"","x":0,"z":0,"folder":0,"slot":0});
    let mut entry = slot.clone();
    entry["type"] = json!("put");
    entry["file"] = json!("0.bin");
    entry["length"] = json!(chunk.len());
    entry["sha1"] = json!(hex::encode(Sha1::digest(&chunk)));
    let batch = serde_json::to_vec(&json!({"operationId":id(5),"sequence":0,"entries":[entry]}))?;
    fs::write(capture.incoming().join("0.ready"), &batch)?;
    capture.accept(&batch, || Ok(()))?;
    let seal = serde_json::to_vec(&json!({
        "operationId": id(5), "batchCount": 1, "expectedBase":version,
        "files": [], "slots":[slot]
    }))?;
    let input = Input::Upload {
        base: &base,
        source: &pool,
        info: Upload {
            session: session.session,
            player: session.account,
            captured_at: 1700000000000,
            mods: Vec::new(),
        },
    };
    let sealed = capture.seal_with_dictionary(&seal, input, supported, || Ok(()))?;
    let target = sealed.target().version()?;
    let original = fs::read(sealed.path())?;
    let digest = sealed.digest();
    assert_eq!(digest, Digest20::from(Sha1::digest(&original)));
    let mut cursor = original.as_slice();
    Envelope::read_header(&mut cursor, StreamType::Upload(digest))?;
    assert_eq!(cursor.var()?, 0);
    assert_eq!(cursor.byte()?, if enabled { 3 } else { 1 });
    submit::stage(&pool, &sealed, true)?;
    drop(sealed);
    drop(pool);
    let pool = WorldPool::open(paths.clone(), || false)?;
    let path = paths.hosting().join("pending-upload/upload.dmup");
    let mut retry = session;
    if renew {
        retry.session = id(6);
    }
    if enabled {
        let ready = submit::ready(&pool, retry, version)?;
        assert!(
            ready
                .reconcile_with_capabilities(receipt, false, false)
                .is_err()
        );
        assert_eq!(fs::read(&path)?, original);
        assert_eq!(pool.read_session_meta()?.unwrap().last_confirmed, version);
    }
    let mut expected = original.clone();
    expected[21..37].copy_from_slice(retry.session.as_bytes());
    let expected_hash = Digest20::from(Sha1::digest(&expected));
    for supports_retry in [enabled, true] {
        let ready = submit::ready(&pool, retry, version)?;
        let Reconciled::Upload(request) =
            ready.reconcile_with_capabilities(receipt, false, supports_retry)?
        else {
            bail!("expected retry")
        };
        let mut bytes = Vec::new();
        request.open_body()?.read_to_end(&mut bytes)?;
        assert_eq!(bytes, expected);
        assert_eq!(request.sha1(), expected_hash);
        assert_eq!(fs::read(&path)?, original);
    }
    let ready = submit::ready(&pool, retry, version)?;
    let wrong = remote::Receipt {
        version: target,
        upload_sha1: Some([0; 20]),
    };
    assert!(
        ready
            .reconcile_with_capabilities(wrong, true, enabled)
            .is_err()
    );
    assert_eq!(fs::read(&path)?, original);
    let ready = submit::ready(&pool, retry, version)?;
    let receipt = remote::Receipt {
        version: target,
        upload_sha1: Some(expected_hash),
    };
    assert!(matches!(
        ready.reconcile_with_capabilities(receipt, true, false)?,
        Reconciled::Confirmed(v) if v == target
    ));
    assert_eq!(pool.current(true)?.unwrap().version()?, target);
    assert_eq!(
        pool.store().get(Key(Kind::Terrain, Object::of(&chunk)?))?,
        chunk
    );
    assert!(!path.exists());
    println!(
        "frozen enabled={enabled} renew={renew} bytes={} OK",
        original.len()
    );
    Ok(())
}

pub fn check() -> Result<()> {
    for enabled in [false, true] {
        for renew in [false, true] {
            check_retry(enabled, renew)?;
        }
    }
    Ok(())
}

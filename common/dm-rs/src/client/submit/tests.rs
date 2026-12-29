use super::*;
use crate::{
    client::{ObjectSource, cache::CachePaths},
    wire::{Delta, Envelope, File as Record, Key, Kind, Manifest, Object, Records, Upload},
};
use anyhow::bail;
use tempfile::tempdir;

mod interruption;

fn id(number: u128) -> Uuid {
    Uuid::from_u128(0x01900000_0000_7000_8000_000000000000 + number)
}

fn session(number: u128) -> Session {
    Session {
        host: id(2),
        session: id(number),
        account: id(1),
    }
}

fn manifest(sequence: u32, bytes: &[u8]) -> Result<Manifest> {
    Ok(Manifest {
        host: id(2),
        sequence,
        cycle: id(sequence.into()),
        records: Records {
            groups: Default::default(),
            files: [("level.dat".into(), Record::Raw(Object::of(bytes)?))].into(),
        },
    })
}

fn unsubmitted(game: &Path) -> Result<(WorldPool, Version, Version, Vec<u8>)> {
    let paths = CachePaths::new(game, "https://rdi.calebxzhou.cn:15566/", id(1), id(2))?;
    let pool = WorldPool::open(paths, || false)?;
    let base = manifest(127, b"old")?;
    let target = manifest(128, b"new")?;
    pool.put(Key(Kind::Raw, Object::of(b"old")?), b"old", None)?;
    pool.publish(&base)?;
    std::fs::create_dir_all(pool.paths().hosting().join("world"))?;
    open(&pool, base.version()?)?;
    let mut bytes = Vec::new();
    Envelope::Upload(
        Upload {
            session: id(7),
            player: id(1),
            captured_at: 1700000000000,
            mods: vec![],
        },
        Delta {
            host: id(2),
            base: base.version()?,
            target: target.version()?,
            records: target.records.clone(),
        },
    )
    .encode(&mut bytes, Some(&base), |_| Ok(b"new".to_vec()))?;
    let path = game.join("candidate.dmup");
    std::fs::write(&path, &bytes)?;
    Ok((pool, base.version()?, target.version()?, bytes))
}

fn fixture(game: &Path, final_upload: bool) -> Result<(WorldPool, Version, Version, Vec<u8>)> {
    let (pool, base, target, bytes) = unsubmitted(game)?;
    stage_file(
        &pool,
        &game.join("candidate.dmup"),
        target,
        Sha1::digest(&bytes).into(),
        final_upload,
    )?;
    Ok((pool, base, target, bytes))
}

fn status(version: Version, sha1: Option<Digest20>) -> Receipt {
    Receipt {
        version,
        upload_sha1: sha1,
    }
}

fn request(pool: &WorldPool, base: Version, session: Session) -> Result<Request<'_>> {
    let base = registration_base(pool, base)?;
    let Reconciled::Upload(request) =
        ready(pool, session, base)?.reconcile(status(base, None), false)?
    else {
        bail!("expected a retry request");
    };
    Ok(request)
}

#[test]
fn same_session_retries_original_bytes_and_settles_a_lost_receipt_once() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, original) = fixture(game.path(), false)?;
    let paths = pool.paths().clone();
    drop(pool);
    let pool = WorldPool::open(paths, || false)?;
    let upload = request(&pool, base, session(7))?;
    let mut bytes = Vec::new();
    upload.open_body()?.read_to_end(&mut bytes)?;
    assert_eq!(original, bytes);
    let digest = upload.sha1();
    drop(upload);
    let wrong = status(target, Some([5; 20]));
    assert!(
        ready(&pool, session(7), base)?
            .reconcile(wrong, false)
            .is_err()
    );
    assert_eq!(metadata(&pool)?.last_confirmed, base);
    let receipt = status(target, Some(digest));
    assert!(
        matches!(ready(&pool, session(7), base)?.reconcile(receipt, false)?, Reconciled::Confirmed(version) if version == target)
    );
    assert_eq!(metadata(&pool)?.last_confirmed, target);
    assert!(metadata(&pool)?.pending_upload.is_none());
    assert!(!body(&pool).exists());
    assert_eq!(pool.get(Key(Kind::Raw, Object::of(b"new")?))?, b"new");
    assert_eq!(registration_base(&pool, target)?, target);
    assert!(ready(&pool, session(7), base).is_err());
    Ok(())
}

#[test]
fn final_upload_is_resealed_for_a_new_ready_session_without_overwriting_original() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, original) = fixture(game.path(), true)?;
    save_failed(&pool)?;
    assert_eq!(metadata(&pool)?.state, SessionState::FinalUploadTimedOut);
    let first = request(&pool, base, session(8))?;
    let mut expected = original.clone();
    expected[21..37].copy_from_slice(id(8).as_bytes());
    let mut bytes = Vec::new();
    first.open_body()?.read_to_end(&mut bytes)?;
    assert_eq!(bytes, expected);
    assert_eq!(std::fs::read(body(&pool))?, original);
    let digest = first.sha1();
    drop(first);
    let second = request(&pool, base, session(8))?;
    assert_eq!(second.sha1(), digest);
    assert_eq!(second.accept(target, true)?, target);
    assert_eq!(metadata(&pool)?.state, SessionState::Clean);
    assert!(!retry(&pool).exists());
    Ok(())
}

#[test]
fn stale_receipts_cannot_settle_an_upload_after_a_new_registration() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, original) = fixture(game.path(), true)?;
    let old = request(&pool, base, session(7))?;
    let new = request(&pool, base, session(8))?;
    assert!(old.open_body().is_err());
    assert!(old.accept(target, true).is_err());
    assert_eq!(std::fs::read(body(&pool))?, original);
    assert_eq!(metadata(&pool)?.last_confirmed, base);
    assert_eq!(new.accept(target, true)?, target);
    Ok(())
}

#[test]
fn a_late_periodic_receipt_does_not_clear_a_failed_final_save() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, _) = fixture(game.path(), false)?;
    let upload = request(&pool, base, session(7))?;
    save_failed(&pool)?;
    assert_eq!(upload.accept(target, true)?, target);
    assert_eq!(metadata(&pool)?.state, SessionState::FinalSaveFailed);
    assert_eq!(metadata(&pool)?.last_confirmed, target);
    Ok(())
}

#[test]
fn new_session_discards_previous_periodic_only_after_base_is_confirmed() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, original) = fixture(game.path(), false)?;
    let conflict = Version {
        cycle: id(99),
        ..target
    };
    assert!(registration_base(&pool, conflict).is_err());
    assert!(
        ready(&pool, session(8), base)?
            .reconcile(status(conflict, None), false)
            .is_err()
    );
    assert_eq!(std::fs::read(body(&pool))?, original);
    assert!(matches!(
        ready(&pool, session(8), base)?.reconcile(status(base, None), false)?,
        Reconciled::Recapture
    ));
    assert_eq!(metadata(&pool)?.last_confirmed, base);
    assert!(metadata(&pool)?.pending_upload.is_none());
    assert!(!body(&pool).exists());
    Ok(())
}

#[test]
fn final_reconnect_confirms_only_the_original_target_within_budget() -> Result<()> {
    use std::time::Duration;
    let game = tempdir()?;
    let (pool, base, target, original) = fixture(game.path(), true)?;
    let budget = FinalBudget::from_remaining(Duration::from_secs(20));
    let expired = FinalBudget::from_remaining(Duration::ZERO);
    let conflict = Version {
        digest: [9; 20],
        ..target
    };
    assert!(final_registration_base(&pool, target, target, expired).is_err());
    assert!(final_registration_base(&pool, conflict, target, budget).is_err());
    assert!(final_registration_base(&pool, target, conflict, budget).is_err());
    assert_eq!(metadata(&pool)?.last_confirmed, base);
    assert_eq!(std::fs::read(body(&pool))?, original);
    assert_eq!(
        final_registration_base(&pool, target, target, budget)?,
        target
    );
    assert_eq!(metadata(&pool)?.state, SessionState::Clean);
    assert!(metadata(&pool)?.pending_upload.is_none());
    assert!(!body(&pool).exists());
    assert_eq!(
        final_registration_base(&pool, target, target, budget)?,
        target
    );
    Ok(())
}

#[test]
fn final_reconnect_cannot_mark_a_periodic_or_failed_save_clean() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, original) = fixture(game.path(), false)?;
    save_failed(&pool)?;
    let budget = FinalBudget::from_remaining(std::time::Duration::from_secs(20));
    assert!(final_registration_base(&pool, target, target, budget).is_err());
    assert_eq!(metadata(&pool)?.state, SessionState::FinalSaveFailed);
    assert_eq!(metadata(&pool)?.last_confirmed, base);
    assert_eq!(std::fs::read(body(&pool))?, original);
    Ok(())
}

#[test]
fn registration_settles_a_known_target_even_after_pointer_only_commit() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, _) = fixture(game.path(), true)?;
    let pending = metadata(&pool)?.pending_upload.unwrap();
    let current = pool.current(true)?.unwrap();
    let overlay = archive::verify(&pool, &current, &pending)?.unwrap();
    pool.put(Key(Kind::Raw, Object::of(b"new")?), b"new", None)?;
    pool.publish(&overlay.target)?;
    drop(overlay);
    assert_eq!(metadata(&pool)?.last_confirmed, base);
    let paths = pool.paths().clone();
    drop(pool);
    let pool = WorldPool::open(paths, || false)?;
    assert_eq!(registration_base(&pool, target)?, target);
    assert_eq!(metadata(&pool)?.state, SessionState::Hosting);
    assert_eq!(metadata(&pool)?.last_confirmed, target);
    assert!(!body(&pool).exists());
    Ok(())
}

#[test]
fn unconfirmed_bytes_and_corrupt_packets_are_never_replayed() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, original) = fixture(game.path(), false)?;
    let mut data = original.clone();
    *data.last_mut().unwrap() ^= 1;
    std::fs::write(body(&pool), &data)?;
    assert!(request(&pool, base, session(7)).is_err());
    assert_eq!(metadata(&pool)?.last_confirmed, base);
    assert_eq!(std::fs::read(body(&pool))?, data);
    let mut meta = metadata(&pool)?;
    meta.pending_upload = None;
    pool.save_session_meta(&meta)?;
    assert!(request(&pool, base, session(7)).is_err());
    assert!(
        stage_file(
            &pool,
            &game.path().join("candidate.dmup"),
            target,
            Sha1::digest(original).into(),
            false
        )
        .is_err()
    );
    assert_eq!(std::fs::read(body(&pool))?, data);
    Ok(())
}

#[test]
fn final_receipt_must_match_the_original_or_exact_resealed_packet() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, original) = fixture(game.path(), true)?;
    let digest = request(&pool, base, session(8))?.sha1();
    for wrong in [None, Some([17; 20])] {
        assert!(
            ready(&pool, session(8), base)?
                .reconcile(status(target, wrong), true)
                .is_err()
        );
        assert_eq!(metadata(&pool)?.last_confirmed, base);
        assert_eq!(std::fs::read(body(&pool))?, original);
    }
    assert!(
        matches!(ready(&pool, session(8), base)?.reconcile(status(target, Some(digest)), true)?,
        Reconciled::Confirmed(version) if version == target)
    );
    assert_eq!(metadata(&pool)?.state, SessionState::Clean);
    Ok(())
}

#[test]
fn periodic_and_reopened_final_reconcile_lost_receipts_without_replay() -> Result<()> {
    use crate::client::remote::{self, Failure, Method, Response, Transport};
    use std::time::Duration;
    struct Lost {
        base: Version,
        target: Version,
        digest: Option<Digest20>,
        count: usize,
    }
    impl Transport for Lost {
        fn send(
            &mut self,
            req: remote::Request<'_>,
            check: &dyn Fn() -> Result<()>,
        ) -> Result<Response, Failure> {
            check().map_err(Failure::Unknown)?;
            match req.method {
                Method::Get => {
                    let version = if self.digest.is_some() {
                        self.target
                    } else {
                        self.base
                    };
                    Ok(Response {
                        status: 200,
                        retry_after: None,
                        body: serde_json::json!({
                            "code":0, "data": {"version": version, "uploadSha1": self.digest.map(hex::encode)}
                        }),
                    })
                }
                Method::Post => {
                    self.count += 1;
                    self.digest = req.upload_sha1;
                    Err(Failure::Unknown(anyhow::anyhow!("lost reply")))
                }
                _ => panic!("unexpected request"),
            }
        }
    }
    for final_upload in [false, true] {
        let game = tempdir()?;
        let (pool, base, target, original) = fixture(game.path(), final_upload)?;
        let mut http = Lost {
            base,
            target,
            digest: None,
            count: 0,
        };
        let version = if final_upload {
            ready(&pool, session(8), base)?.resume_pending(
                &mut http,
                FinalBudget::from_remaining(Duration::from_secs(5)),
            )?
        } else {
            ready(&pool, session(7), base)?.submit_periodic(&mut http)?
        };
        assert_eq!(version, target);
        assert_eq!(http.count, 1);
        let mut expected = original;
        if final_upload {
            expected[21..37].copy_from_slice(id(8).as_bytes());
        }
        assert_eq!(http.digest, Some(Sha1::digest(expected).into()));
        assert_eq!(metadata(&pool)?.state, SessionState::Hosting);
        assert!(metadata(&pool)?.pending_upload.is_none());
    }
    Ok(())
}

#[test]
fn final_budget_is_shared_by_the_upload_and_lost_receipt_probe() -> Result<()> {
    use crate::client::remote::{self, Failure, Method, Response, Transport};
    use std::time::Duration;
    struct LostReply {
        base: Version,
        target: Version,
        sha: Option<String>,
        attempts: Vec<(Method, Duration)>,
    }
    impl Transport for LostReply {
        fn send(
            &mut self,
            req: remote::Request<'_>,
            check: &dyn Fn() -> Result<()>,
        ) -> Result<Response, Failure> {
            check().map_err(Failure::Unknown)?;
            self.attempts.push((req.method, req.timeout));
            match req.method {
                Method::Get => {
                    let version = if self.sha.is_some() {
                        self.target
                    } else {
                        self.base
                    };
                    Ok(Response {
                        status: 200,
                        retry_after: None,
                        body: serde_json::json!({"code":0,"data":{"version":version,"uploadSha1":self.sha}}),
                    })
                }
                Method::Post => {
                    assert!(self.sha.is_none(), "must not replay a committed upload");
                    self.sha = req.upload_sha1.map(hex::encode);
                    Err(Failure::Unknown(anyhow::anyhow!("dropped reply")))
                }
                _ => panic!("unexpected final sync request"),
            }
        }
    }
    let game = tempdir()?;
    let (pool, base, target, original) = fixture(game.path(), true)?;
    let mut http = LostReply {
        base,
        target,
        sha: None,
        attempts: vec![],
    };
    let expired = FinalBudget::from_remaining(Duration::ZERO);
    assert!(
        ready(&pool, session(7), base)?
            .finish_final(&mut http, expired)
            .is_err()
    );
    assert!(http.attempts.is_empty());
    assert_eq!(metadata(&pool)?.state, SessionState::FinalUploadTimedOut);
    assert_eq!(std::fs::read(body(&pool))?, original);
    let budget = FinalBudget::from_remaining(Duration::from_secs(5));
    let before = budget.remaining();
    assert_eq!(final_registration_base(&pool, base, target, budget)?, base);
    assert_eq!(
        ready(&pool, session(8), base)?.finish_final(&mut http, budget)?,
        target
    );
    let [
        (Method::Get, first),
        (Method::Post, second),
        (Method::Get, third),
    ] = http.attempts[..]
    else {
        panic!("unexpected requests {:?}", http.attempts)
    };
    assert!(before >= first && first >= second && second > third);
    let mut resealed = original;
    resealed[21..37].copy_from_slice(id(8).as_bytes());
    assert_eq!(http.sha, Some(hex::encode(Sha1::digest(resealed))));
    assert_eq!(metadata(&pool)?.state, SessionState::Clean);
    assert!(!body(&pool).exists());
    Ok(())
}

#[test]
fn final_budget_never_waits_past_retry_after_or_marks_periodic_as_clean() -> Result<()> {
    use crate::client::remote::{self, Failure, Response, Transport};
    use std::time::Duration;
    struct Busy(usize);
    impl Transport for Busy {
        fn send(
            &mut self,
            _: remote::Request<'_>,
            _: &dyn Fn() -> Result<()>,
        ) -> Result<Response, Failure> {
            self.0 += 1;
            Err(Failure::Retryable {
                message: "busy".into(),
                retry_after: Some(Duration::from_secs(30)),
            })
        }
    }
    for final_upload in [false, true] {
        let game = tempdir()?;
        let (pool, base, _, original) = fixture(game.path(), final_upload)?;
        let budget = FinalBudget::from_remaining(Duration::from_secs(60));
        assert!(budget.remaining() <= Duration::from_secs(20));
        let mut http = Busy(0);
        assert!(
            ready(&pool, session(7), base)?
                .finish_final(&mut http, budget)
                .is_err()
        );
        assert_eq!(http.0, usize::from(final_upload));
        assert_eq!(metadata(&pool)?.last_confirmed, base);
        assert_ne!(metadata(&pool)?.state, SessionState::Clean);
        assert_eq!(std::fs::read(body(&pool))?, original);
    }
    Ok(())
}

#[test]
fn frozen_dictionary_upload_requires_the_current_server_capability() -> Result<()> {
    let temp = tempdir()?;
    let game = temp.path();
    let paths = CachePaths::new(game, "https://rdi.calebxzhou.cn:15566/", id(1), id(2))?;
    let pool = WorldPool::open(paths, || false)?;
    let old: Vec<_> = (0..4096u32).map(|i| (i * i / 13 + i * 3) as u8).collect();
    let mut new = old.clone();
    new[200] ^= 1;
    let nbt = |sequence, bytes: &[u8]| -> Result<Manifest> {
        let mut m = manifest(sequence, bytes)?;
        m.records
            .files
            .insert("level.dat".into(), Record::Nbt(Object::of(bytes)?));
        Ok(m)
    };
    let base = nbt(1, &old)?;
    let target = nbt(2, &new)?;
    pool.put(Key(Kind::Nbt, Object::of(&old)?), &old, None)?;
    pool.publish(&base)?;
    std::fs::create_dir_all(pool.paths().hosting().join("world"))?;
    open(&pool, base.version()?)?;
    let upload = Envelope::Upload(
        Upload {
            session: id(7),
            player: id(1),
            captured_at: 1,
            mods: vec![],
        },
        Delta {
            host: id(2),
            base: base.version()?,
            target: target.version()?,
            records: target.records.clone(),
        },
    );
    let mut bytes = Vec::new();
    let sha = upload.encode_upload_with_dictionary(
        &mut bytes,
        &base,
        |_| Ok(new.clone()),
        |k| pool.get(k),
    )?;
    let path = game.join("candidate.dmup");
    std::fs::write(&path, &bytes)?;
    stage_file(&pool, &path, target.version()?, sha, true)?;
    let confirmed = registration_base(&pool, base.version()?)?;
    let next = session(8);
    let ready = ready(&pool, next, confirmed)?;
    assert!(
        (Ready { ..ready })
            .reconcile(status(confirmed, None), false)
            .is_err()
    );
    assert_eq!(std::fs::read(body(&pool))?, bytes);
    let Reconciled::Upload(request) =
        ready.reconcile_with_capabilities(status(confirmed, None), false, true)?
    else {
        bail!("expected a retry request");
    };
    let mut retry = Vec::new();
    request.open_body()?.read_to_end(&mut retry)?;
    assert_eq!(&retry[21..37], next.session.as_bytes());
    assert_eq!(&retry[37..], &bytes[37..]);
    assert_eq!(std::fs::read(body(&pool))?, bytes);
    request.accept(target.version()?, true)?;
    let key = Key(Kind::Nbt, Object::of(&new)?);
    assert_eq!(
        crate::wire::unpack_full(&pool.payload(key)?, new.len())?,
        new
    );
    Ok(())
}

use super::*;
use crate::{api::server::ServerApi, dm::prefetch::tests::account, test_dir::TestDir};
use rdi_dm::wire::{Manifest, Records};

fn identity() -> Identity {
    let origin = "http://127.0.0.1:15566/";
    let mut identity = account(&ServerApi::with_token(origin, "login"));
    identity.origin = origin.to_owned();
    identity.managed = true;
    identity
}

#[test]
fn writer_requires_managed_identity_before_opening_a_cache() {
    let root = TestDir::new("dm-writer-unmanaged");
    let mut identity = identity();
    identity.managed = false;
    let mut writer = Writer::default();
    let host = Uuid::now_v7();
    assert!(
        writer
            .registration(&identity, &root, host, &Cancellation::default())
            .is_err()
    );
    assert!(!root.join("rdi").exists());
    assert!(!writer.uncertain());
}

#[test]
fn stale_callbacks_and_cross_account_ready_do_not_change_the_active_binding() -> Result<()> {
    fn sendable<T: Send>() {}
    sendable::<Writer>();
    let root = TestDir::new("dm-writer-session");
    let identity = identity();
    let host = Uuid::now_v7();
    let session = Session {
        account: identity.account_id,
        host,
        session: Uuid::now_v7(),
    };
    let base = Manifest {
        host,
        sequence: 1,
        cycle: Uuid::now_v7(),
        records: Records::default(),
    }
    .version()?;
    let mut writer = Writer::default();
    let stop = Cancellation::default();
    assert!(
        writer
            .ready_checked(&identity, &root, session, base, &stop)
            .is_err()
    );
    writer.registration = Some(Registration {
        paths: paths(&identity, &root, host)?,
        base,
        session: None,
        upload_dictionary: false,
    });
    let mut other = identity.clone();
    other.account_id = Uuid::now_v7();
    assert!(
        writer
            .ready_checked(&other, &root, session, base, &stop)
            .is_err()
    );
    let wrong = Session {
        account: other.account_id,
        ..session
    };
    assert!(
        writer
            .ready_checked(&identity, &root, wrong, base, &stop)
            .is_err()
    );
    for changed in [
        Version {
            cycle: Uuid::now_v7(),
            ..base
        },
        Version {
            digest: [7; 20],
            ..base
        },
    ] {
        assert!(
            writer
                .ready_checked(&identity, &root, session, changed, &stop)
                .is_err()
        );
    }
    assert!(writer.registration.as_ref().unwrap().session.is_none());
    let old = Session {
        session: Uuid::now_v7(),
        ..session
    };
    writer.registration.as_mut().unwrap().session = Some(session);
    assert!(!writer.upload_dictionary(session));
    writer.registration.as_mut().unwrap().upload_dictionary = true;
    assert!(writer.upload_dictionary(session));
    assert!(!writer.upload_dictionary(old));
    writer.disconnected(old);
    assert!(writer.upload_dictionary(session));
    assert_eq!(writer.registration.as_ref().unwrap().session, Some(session));
    writer.disconnected(session);
    assert!(!writer.upload_dictionary(session));
    assert!(writer.registration.is_none());
    assert!(!root.join("rdi").exists());
    Ok(())
}

#[test]
fn failures_remain_visible_to_restart_even_after_disconnection() -> Result<()> {
    let root = TestDir::new("dm-writer-failure");
    let identity = identity();
    let host = Uuid::now_v7();
    let paths = paths(&identity, &root, host)?;
    let stop = Cancellation::default();
    let mut writer = Writer::default();
    let pool = pool(paths.clone(), &stop)?;
    let manifest = Manifest {
        host,
        sequence: 1,
        cycle: Uuid::now_v7(),
        records: Records::default(),
    };
    pool.publish(&manifest)?;
    std::fs::create_dir_all(paths.hosting().join("world"))?;
    submit::open(&pool, manifest.version()?)?;
    drop(pool);
    writer.save_failed(&identity, &root, host, &stop)?;
    assert!(writer.uncertain());
    let reopened = WorldPool::open(paths, || false)?;
    assert_eq!(
        reopened.read_session_meta()?.unwrap().state,
        SessionState::FinalSaveFailed
    );
    Ok(())
}

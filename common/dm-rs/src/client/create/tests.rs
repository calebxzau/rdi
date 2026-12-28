use super::*;
use std::{fs as stdfs, io::Read};
use tempfile::tempdir;

mod interruption;

const ORIGIN: &str = "https://rdi.calebxzhou.cn:15566/";

fn id(number: u128) -> Uuid {
    Uuid::from_u128(0x01900000_0000_7000_8000_000000000000 + number)
}

fn fixture(game: &Path) -> Result<(Creation, Vec<u8>, Created)> {
    let bytes = hex::decode(
        include_str!("../../../../dm-v3-vectors/kotlin.txt")
            .lines()
            .find_map(|line| line.strip_prefix("initial="))
            .unwrap(),
    )?;
    let path = game.join("first.dmin");
    stdfs::write(&path, &bytes)?;
    let sha1 = bytes[bytes.len() - 20..].try_into()?;
    let creation = Creation::stage_file(game, ORIGIN, id(3), &path, sha1, || false)?;
    let manifest = creation.verify(None)?;
    let host = id(4);
    let receipt = Created {
        host,
        version: Manifest { host, ..manifest }.version()?,
    };
    Ok((creation, bytes, receipt))
}

#[test]
fn retry_uses_original_dmin_after_restart_and_persists_first_receipt() -> Result<()> {
    let game = tempdir()?;
    let (creation, bytes, receipt) = fixture(game.path())?;
    assert_eq!(creation.request_id(), id(1));
    assert!(Creation::resume(game.path(), ORIGIN, id(3), id(1), || false).is_err());
    drop(creation);
    let mut creation = Creation::resume(game.path(), ORIGIN, id(3), id(1), || false)?;
    let mut retry = Vec::new();
    creation.open_body()?.read_to_end(&mut retry)?;
    assert_eq!(retry, bytes);
    creation.accept(receipt)?;
    creation.accept(receipt)?;
    drop(creation);
    let creation = Creation::resume(game.path(), ORIGIN, id(3), id(1), || false)?;
    assert_eq!(creation.receipt(), Some(receipt));
    assert!(creation.open_body().is_err());
    let pool = WorldPool::open(creation.paths(game.path())?, || false)?;
    let manifest = creation.publish(&pool, receipt.version, true)?;
    assert_eq!(pool.current(true)?, Some(manifest));
    Ok(())
}

#[test]
fn complete_copy_and_metadata_are_published_together_after_authority_check() -> Result<()> {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    let game = tempdir()?;
    let (mut creation, _, receipt) = fixture(game.path())?;
    creation.accept(receipt)?;
    let pool = WorldPool::open(creation.paths(game.path())?, || false)?;
    creation.publish(&pool, receipt.version, true)?;
    let copy = creation.directory.join("copy/world");
    stdfs::create_dir_all(&copy)?;
    let mut level = GzEncoder::new(Vec::new(), Compression::fast());
    level.write_all(b"\x0a\0\0\x0a\0\x04Data\0\0")?;
    stdfs::write(copy.join("level.dat"), level.finish()?)?;
    stdfs::write(copy.join("local-only.bin"), b"outside the shared save")?;
    let advanced = Version {
        sequence: 2,
        cycle: id(9),
        ..receipt.version
    };
    assert!(creation.install_copy(&pool, || Ok(advanced)).is_err());
    assert!(!pool.paths().hosting().exists());
    assert!(copy.is_dir());
    let lock = SaveSourceLock::acquire(&copy)?;
    assert!(
        creation
            .install_copy(&pool, || Ok(receipt.version))
            .is_err()
    );
    drop(lock);
    assert_eq!(
        creation.install_copy(&pool, || Ok(receipt.version))?,
        receipt.version
    );
    let world = pool.paths().hosting().join("world");
    assert_eq!(
        stdfs::read(world.join("local-only.bin"))?,
        b"outside the shared save"
    );
    assert_eq!(
        pool.read_session_meta()?.unwrap().last_confirmed,
        receipt.version
    );
    assert!(!copy.exists());
    assert!(!creation.body().exists());
    drop(creation);
    let creation = Creation::resume(game.path(), ORIGIN, id(3), id(1), || false)?;
    assert_eq!(creation.receipt(), Some(receipt));
    assert!(creation.open_body().is_err());
    assert_eq!(
        creation.install_copy(&pool, || Ok(receipt.version))?,
        receipt.version
    );
    Ok(())
}

#[test]
fn a_first_receipt_does_not_authorize_opening_an_advanced_or_ineligible_host() -> Result<()> {
    let game = tempdir()?;
    let (mut creation, _, receipt) = fixture(game.path())?;
    let newer = Version {
        sequence: 2,
        cycle: id(8),
        ..receipt.version
    };
    assert!(
        creation
            .accept(Created {
                version: newer,
                ..receipt
            })
            .is_err()
    );
    creation.accept(receipt)?;
    let pool = WorldPool::open(creation.paths(game.path())?, || false)?;
    assert!(creation.publish(&pool, receipt.version, false).is_err());
    assert!(creation.publish(&pool, newer, true).is_err());
    assert!(pool.current(true)?.is_none());
    assert!(creation.body().is_file());
    Ok(())
}

#[test]
fn damaged_request_or_old_marker_alone_cannot_be_replayed() -> Result<()> {
    let game = tempdir()?;
    let (creation, mut original, _) = fixture(game.path())?;
    let directory = creation.directory.clone();
    let path = creation.body();
    drop(creation);
    assert!(Creation::resume(game.path(), ORIGIN, id(4), id(1), || false).is_err());
    assert!(
        Creation::resume(game.path(), "https://other.invalid/", id(3), id(1), || {
            false
        })
        .is_err()
    );
    *original.last_mut().unwrap() ^= 1;
    stdfs::write(&path, &original)?;
    assert!(Creation::resume(game.path(), ORIGIN, id(3), id(1), || false).is_err());
    stdfs::remove_file(directory.join("request.json"))?;
    stdfs::write(directory.join("upload.started"), [1])?;
    assert!(Creation::resume(game.path(), ORIGIN, id(3), id(1), || false).is_err());
    assert_eq!(stdfs::read(path)?, original);
    Ok(())
}

#[test]
fn legacy_creation_requires_matching_sealed_input() -> Result<()> {
    let game = tempdir()?;
    let (creation, bytes, _) = fixture(game.path())?;
    stdfs::remove_file(creation.directory.join("request.json"))?;
    drop(creation);
    let (creation, _, _) = fixture(game.path())?;
    assert_eq!(stdfs::read(creation.body())?, bytes);
    Ok(())
}

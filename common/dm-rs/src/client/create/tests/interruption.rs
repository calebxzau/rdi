use super::*;
use std::process::Command;

const WORKSPACE: &str = "RDI_DM_CREATE_CRASH_TEST_WORKSPACE";
const PHASE: &str = "RDI_DM_CREATE_CRASH_TEST_PHASE";
const EXIT: i32 = 88;

#[test]
fn child() -> Result<()> {
    let Some(game) = std::env::var_os(WORKSPACE) else {
        return Ok(());
    };
    let game = Path::new(&game);
    let phase = std::env::var(PHASE)?;
    let (mut creation, _, receipt) = fixture(game)?;
    match phase.as_str() {
        "request" => {
            let mut sent = Vec::new();
            creation.open_body()?.read_to_end(&mut sent)?;
            stdfs::write(game.join("sent.dmin"), sent)?;
        }
        "receipt" => creation.accept(receipt)?,
        "published" => {
            creation.accept(receipt)?;
            let pool = WorldPool::open(creation.paths(game)?, || false)?;
            creation.publish(&pool, receipt.version, true)?;
        }
        _ => bail!("unexpected creation boundary"),
    }
    std::process::exit(EXIT);
}

#[test]
fn request_and_first_receipt_survive_restart_without_replacing_the_local_copy() -> Result<()> {
    for phase in ["request", "receipt", "published"] {
        let game = tempdir()?;
        let copy = game.path().join("original/world");
        stdfs::create_dir_all(&copy)?;
        stdfs::write(copy.join("local.bin"), b"local player data")?;
        let output = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "client::create::tests::interruption::child",
                "--nocapture",
            ])
            .env(WORKSPACE, game.path())
            .env(PHASE, phase)
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(EXIT),
            "{phase}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let mut creation = Creation::resume(game.path(), ORIGIN, id(3), id(1), || false)?;
        let original = stdfs::read(game.path().join("first.dmin"))?;
        assert_eq!(stdfs::read(creation.body())?, original);
        if phase == "request" {
            let mut retry = Vec::new();
            creation.open_body()?.read_to_end(&mut retry)?;
            assert_eq!(retry, stdfs::read(game.path().join("sent.dmin"))?);
            let host = id(4);
            let version = Manifest {
                host,
                ..creation.verify(None)?
            }
            .version()?;
            creation.accept(Created { host, version })?;
        }
        assert!(creation.open_body().is_err());
        let receipt = creation.receipt().unwrap();
        let pool = WorldPool::open(creation.paths(game.path())?, || false)?;
        assert_eq!(pool.current(true)?.is_some(), phase == "published");
        let advanced = Version {
            sequence: 2,
            cycle: id(8),
            ..receipt.version
        };
        assert!(creation.publish(&pool, advanced, true).is_err());
        assert_eq!(stdfs::read(copy.join("local.bin"))?, b"local player data");
        assert_eq!(
            creation.publish(&pool, receipt.version, true)?.version()?,
            receipt.version
        );
        assert_eq!(stdfs::read(copy.join("local.bin"))?, b"local player data");
    }
    Ok(())
}

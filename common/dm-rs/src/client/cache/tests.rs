use super::*;
use crate::wire::{File, Kind, Mode, Object, Records, pack};
use std::{
    fs as stdfs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tempfile::tempdir;
use uuid::Uuid;

const ORIGIN: &str = "https://rdi.calebxzhou.cn:15566/";
const LEGACY: &str = "https://bkrdi.calebxzhou.cn:15566/";
const RAW: &[u8] = b"existing raw data";
const NBT: &[u8] = b"complete synthetic NBT payload";

#[cfg(windows)]
#[test]
fn staged_move_rechecks_cancellation_after_a_windows_reader_blocks_publication() -> Result<()> {
    use std::{cell::RefCell, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    for cancel in [false, true] {
        let dir = tempdir()?;
        let path = dir.path().join("current.bin");
        stdfs::write(&path, b"old")?;
        let reader = RefCell::new(Some(
            stdfs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(&path)?,
        ));
        let attempts = std::cell::Cell::new(0);
        let result = fs::publish(&path, b"new", || {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 2 {
                drop(reader.borrow_mut().take());
                ensure!(!cancel, "cancelled");
            }
            Ok(())
        });
        assert!(attempts.get() >= 2);
        if cancel {
            assert_eq!(result.unwrap_err().to_string(), "cancelled");
            assert_eq!(stdfs::read(&path)?, b"old");
        } else {
            result?;
            assert_eq!(stdfs::read(&path)?, b"new");
        }
        assert_eq!(stdfs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

fn id(suffix: u128) -> Uuid {
    Uuid::from_u128(0x01900000_0000_7000_8000_000000000000 + suffix)
}

fn paths(game: &std::path::Path) -> CachePaths {
    CachePaths::new(game, ORIGIN, id(1), id(2)).unwrap()
}

fn key(kind: Kind, raw: &[u8]) -> Key {
    Key(kind, Object::of(raw).unwrap())
}

fn one_manifest() -> Manifest {
    Manifest {
        host: id(2),
        sequence: 127,
        cycle: id(3),
        records: Records {
            groups: Default::default(),
            files: [
                ("a".into(), File::Raw(Object::of(RAW).unwrap())),
                ("b".into(), File::Raw(Object::of(RAW).unwrap())),
                ("empty".into(), File::Raw(Object::of(&[]).unwrap())),
                ("level.dat".into(), File::Nbt(Object::of(NBT).unwrap())),
            ]
            .into(),
        },
    }
}

fn object_file(pool: &WorldPool, key: Key) -> PathBuf {
    pool.paths.root().join("objects").join(format!(
        "{:x}/{}_{:016x}_{}.obj",
        key.1.hash >> 60,
        key.0 as u8,
        key.1.hash,
        key.1.size,
    ))
}

#[test]
fn kotlin_pointer_manifest_and_object_layout_are_interoperable() -> Result<()> {
    // Produced by the NeoForge Kotlin WorldPool from the shared v3 target sample.
    const POINTER: &str = "019000000000700080000000000000048001019000000000700080000000000000064793ff0f6c29df0821aee36b96ebaef94b4703932e8352f1";
    const MANIFEST: &str = concat!(
        "28b52ffd24b2f504000409444d4d460101900000000070008000048006020003fe010002000d8c05582d1161d68004ff07d236243c20f706ec030900000010",
        "64696d656e73696f6e732f6d6f642f61040101010308e2b574c6d4197c030a000000050004646174610204042fe7868a0006028caa00aecdcee24bdc3803",
        "000005656d7074790200096c6576656c2e6461740170f689653c263b98030400c0cf8a7001ab89d805eace742200"
    );
    let m = unpack_manifest(&hex::decode(MANIFEST)?)?;
    let game = tempdir()?;
    let pool = WorldPool::open(CachePaths::new(game.path(), ORIGIN, id(1), m.host)?, || {
        false
    })?;
    let pointer = hex::decode(POINTER)?;
    stdfs::write(pool.pointer(), &pointer)?;
    stdfs::write(pool.manifest(m.version()?), hex::decode(MANIFEST)?)?;
    let root = pool.paths().root().join("objects");
    for (name, payload) in [
        (
            "7/1_7c19d4c674b5e208_3.obj",
            "28b52ffd24031900000300feb2f7179a",
        ),
        ("7/3_7c19d4c674b5e208_3.obj", "0300fe"),
        (
            "9/4_983b263c6589f670_3.obj",
            "28b52ffd24031900000500fe34430cbc",
        ),
        (
            "e/0_ec06f7203c2436d2_3.obj",
            "28b52ffd24031900000400fecdfd7ead",
        ),
    ] {
        stdfs::write(root.join(name), hex::decode(payload)?)?;
    }
    let mut terrain = (0..512u32)
        .map(|j| (j * j / 13 + j * 3) as u8)
        .collect::<Vec<_>>();
    terrain[200] = 2;
    pool.put(key(Kind::Terrain, &terrain), &terrain, None)?;
    assert_eq!(pool.current(true)?, Some(m.clone()));
    assert_eq!(pool.get(key(Kind::Nbt, &[5, 0, 254]))?, [5, 0, 254]);
    pool.publish(&m)?;
    assert_eq!(stdfs::read(pool.pointer())?, pointer);
    Ok(())
}

#[test]
fn origin_keys_match_java_write_utf() -> Result<()> {
    assert_eq!(
        origin_cache_key(ORIGIN)?,
        "36963bbe8ec6c7201ef6a93721bd57462c11514f"
    );
    assert_eq!(
        origin_cache_key(LEGACY)?,
        "5a1e89993b98b94db39a1727c6d912c66d86ed00"
    );
    assert_eq!(
        origin_cache_key("http://localhost:15566/存档😀\0")?,
        "e6065df5d744760c46c43da28885bd0766a55f60"
    );
    assert!(origin_cache_key(&"x".repeat(65536)).is_err());
    Ok(())
}

#[test]
fn serialized_for_the_same_game_and_host_across_accounts() -> Result<()> {
    let game = tempdir()?;
    let a = paths(game.path());
    let b = CachePaths::new(game.path(), LEGACY, id(5), id(2))?;
    let other = CachePaths::new(game.path(), ORIGIN, id(1), id(9))?;
    let first = WorldPool::open(a.clone(), || false)?;
    for paths in [a, b.clone()] {
        let Err(error) = WorldPool::open(paths, || false) else {
            anyhow::bail!("second writer admitted");
        };
        assert!(error.is::<LockBusy>());
    }
    let other = WorldPool::open(other, || false)?;
    drop((other, first));
    WorldPool::open(b, || false)?;
    Ok(())
}

#[test]
fn incomplete_download_resumes_and_current_pointer_commits_once() -> Result<()> {
    let game = tempdir()?;
    let paths = paths(game.path());
    let manifest = one_manifest();
    let raw = key(Kind::Raw, RAW);
    let nbt = key(Kind::Nbt, NBT);
    let frame = pack(NBT, 7, &[], MAX_PACKED)?;
    {
        let pool = WorldPool::open(paths.clone(), || false)?;
        assert!(pool.current(true)?.is_none());
        assert_eq!(pool.missing(&manifest)?, [0, 3]);
        pool.stage(&manifest)?;
        pool.put(raw, RAW, None)?;
        assert!(pool.publish(&manifest).is_err());
        assert_eq!(pool.current(true)?, None);
        assert_eq!(pool.missing(&manifest)?, [3]);
    }
    {
        let pool = WorldPool::open(paths.clone(), || false)?;
        assert!(pool.repairing()?);
        assert_eq!(pool.resume()?, Some(manifest.clone()));
        assert_eq!(pool.missing(&manifest)?, [3]);
        assert!(pool.put(nbt, NBT, Some(&frame[1..])).is_err());
        pool.put(nbt, NBT, Some(&frame))?;
        pool.publish(&manifest)?;
        let pointer = stdfs::read(pool.pointer())?;
        assert_eq!(pointer.len(), 57);
        assert_eq!(&pointer[..16], manifest.host.as_bytes());
        assert_eq!(pointer[16], 127);
        assert_eq!(&pointer[17..33], manifest.cycle.as_bytes());
        assert_eq!(&pointer[33..53], &manifest.version()?.digest);
        assert_eq!(
            &pointer[53..],
            &crc32fast::hash(&pointer[..53]).to_le_bytes()
        );
    }
    let pool = WorldPool::open(paths, || false)?;
    assert_eq!(pool.resume()?, Some(manifest.clone()));
    assert_eq!(pool.current(true)?, Some(manifest.clone()));
    assert_eq!(pool.payload(nbt)?, frame);
    assert_eq!(stdfs::read(object_file(&pool, raw))?, RAW);
    pool.finish_publication(&manifest)?;
    assert_eq!(pool.resume()?, None);
    assert!(!pool.repairing()?);
    Ok(())
}

#[test]
fn damaged_same_size_object_forces_repair_without_replacing_current() -> Result<()> {
    let game = tempdir()?;
    let pool = WorldPool::open(paths(game.path()), || false)?;
    let manifest = one_manifest();
    let raw = key(Kind::Raw, RAW);
    pool.put(raw, RAW, None)?;
    pool.put(key(Kind::Nbt, NBT), NBT, None)?;
    pool.publish(&manifest)?;
    pool.finish_publication(&manifest)?;
    let path = object_file(&pool, raw);
    stdfs::write(&path, vec![b'x'; RAW.len()])?;
    assert_eq!(pool.current(false)?, Some(manifest.clone()));
    assert_eq!(pool.current(true)?, None);
    assert!(pool.repairing()?);
    assert!(!path.exists());
    assert_eq!(pool.missing(&manifest)?, [0]);
    pool.put(raw, RAW, None)?;
    pool.publish(&manifest)?;
    pool.finish_publication(&manifest)?;
    assert_eq!(pool.current(true)?, Some(manifest));
    assert!(!pool.repairing()?);
    Ok(())
}

#[test]
fn rejects_conflicting_targets_preserves_base_when_hosting() -> Result<()> {
    let game = tempdir()?;
    let pool = WorldPool::open(paths(game.path()), || false)?;
    let base = one_manifest();
    let raw = key(Kind::Raw, RAW);
    pool.put(raw, RAW, None)?;
    pool.put(key(Kind::Nbt, NBT), NBT, None)?;
    pool.publish(&base)?;
    let mut next = base.clone();
    next.host = id(4);
    assert!(pool.stage(&next).is_err());
    next.host = base.host;
    next.cycle = id(5);
    assert!(pool.stage(&next).is_err());
    next.sequence = 128;
    next.records.files.remove("a");
    next.records.files.remove("b");
    stdfs::create_dir_all(pool.paths.hosting().join("pending-upload"))?;
    pool.stage(&next)?;
    pool.publish(&next)?;
    assert!(pool.stage(&base).is_err());
    assert!(pool.finish_publication(&base).is_err());
    pool.finish_publication(&next)?;
    assert_eq!(pool.current(true)?, Some(next));
    assert!(pool.manifest(base.version()?).exists());
    assert_eq!(pool.get(raw)?, RAW);
    Ok(())
}

#[test]
fn cancellation_leaves_last_confirmed_and_staged_objects() -> Result<()> {
    let game = tempdir()?;
    let paths = paths(game.path());
    let stop = Arc::new(AtomicBool::new(false));
    let monitor = stop.clone();
    let pool = WorldPool::open(paths.clone(), move || monitor.load(Ordering::SeqCst))?;
    let base = one_manifest();
    let raw = key(Kind::Raw, RAW);
    pool.put(raw, RAW, None)?;
    pool.put(key(Kind::Nbt, NBT), NBT, None)?;
    pool.publish(&base)?;
    pool.finish_publication(&base)?;
    let mut staged = base.clone();
    staged.sequence = 128;
    staged.cycle = id(4);
    pool.stage(&staged)?;
    stop.store(true, Ordering::SeqCst);
    assert!(pool.publish(&staged).unwrap_err().is::<Cancelled>());
    assert!(pool.discard_target().unwrap_err().is::<Cancelled>());
    drop(pool);
    let pool = WorldPool::open(paths, || false)?;
    assert_eq!(pool.current(true)?, Some(base));
    assert_eq!(pool.resume()?, Some(staged));
    Ok(())
}

#[test]
fn parses_legacy_pending_record_and_checks_identity() -> Result<()> {
    let game = tempdir()?;
    let paths = paths(game.path());
    let base = one_manifest().version()?;
    let target = Version {
        sequence: 128,
        cycle: id(4),
        digest: [0x12; 20],
    };
    stdfs::create_dir_all(paths.hosting())?;
    let record_path = paths.hosting().join("session-meta.json");
    let mut record = serde_json::json!({
        "hostId": id(2), "accountId": id(1), "origin": LEGACY, "state": "FinalUploadTimedOut",
        "openedBase": base, "lastConfirmed": base,
        "pendingUpload": { "target": target, "sha1": "42".repeat(20), "final": true }
    });
    let original = serde_json::to_vec(&record)?;
    stdfs::write(&record_path, &original)?;
    let pool = WorldPool::open(paths, || false)?;
    assert_eq!(
        pool.read_session_meta()?,
        Some(SessionMeta {
            state: SessionState::FinalUploadTimedOut,
            opened_base: base,
            last_confirmed: base,
            pending_upload: Some(PendingUpload {
                target,
                sha1: [0x42; 20],
                final_upload: true
            }),
        })
    );
    assert_eq!(stdfs::read(&record_path)?, original);
    record["accountId"] = serde_json::json!(id(9));
    stdfs::write(&record_path, serde_json::to_vec(&record)?)?;
    assert!(pool.read_session_meta().is_err());
    record["accountId"] = serde_json::json!(id(1));
    record["origin"] = serde_json::json!("https://example.net:15566/");
    stdfs::write(&record_path, serde_json::to_vec(&record)?)?;
    assert!(pool.read_session_meta().is_err());
    Ok(())
}

#[test]
fn space_limit_denies_prefetch_without_touching_other_accounts() -> Result<()> {
    let game = tempdir()?;
    let pool = WorldPool::open(paths(game.path()), || false)?;
    let other = CachePaths::new(game.path(), ORIGIN, id(9), id(3))?;
    let other = WorldPool::open(other, || false)?;
    let file = other.paths.root().join("evidence");
    stdfs::File::create(&file)?.set_len(3 << 30)?;
    assert!(pool.check_space(&one_manifest(), Mode::Prefetch).is_err());
    assert_eq!(stdfs::metadata(file)?.len(), 3 << 30);
    Ok(())
}

#[cfg(unix)]
#[test]
fn refuses_linked_directories_and_files() -> Result<()> {
    use std::os::unix::fs::symlink;
    let game = tempdir()?;
    let outside = tempdir()?;
    let paths = paths(game.path());
    symlink(outside.path(), game.path().join("rdi"))?;
    assert!(WorldPool::open(paths.clone(), || false).is_err());
    assert_eq!(stdfs::read_dir(outside.path())?.count(), 0);
    stdfs::remove_file(game.path().join("rdi"))?;

    let pool = WorldPool::open(paths, || false)?;
    let object = key(Kind::Raw, RAW);
    let source = outside.path().join("evidence");
    stdfs::write(&source, RAW)?;
    symlink(&source, object_file(&pool, object))?;
    assert!(pool.put(object, RAW, None).is_err());
    stdfs::remove_file(object_file(&pool, object))?;
    stdfs::hard_link(&source, object_file(&pool, object))?;
    assert!(pool.put(object, RAW, None).is_err());
    assert_eq!(stdfs::read(&source)?, RAW);
    Ok(())
}

#[test]
#[ignore = "requires Java 21 or a compatible JDK on PATH"]
fn java_file_channel_and_rust_exclude_each_other() -> Result<()> {
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };
    let game = tempdir()?;
    let paths = paths(game.path());
    let probe = game.path().join("CacheLockProbe.java");
    stdfs::write(
        &probe,
        r#"
import java.nio.channels.FileChannel;
import java.nio.file.Path;
import static java.nio.file.StandardOpenOption.WRITE;
class CacheLockProbe {
    public static void main(String[] args) throws Exception {
        try (var file = FileChannel.open(Path.of(args[0]), WRITE); var lock = file.tryLock()) {
            System.out.println(lock == null ? "busy" : "locked");
            if (lock != null) System.in.read();
        }
    }
}
"#,
    )?;
    for path in [
        paths.root().join("lock"),
        paths.dm.join("locks").join(id(2).to_string()).join("lock"),
    ] {
        let pool = WorldPool::open(paths.clone(), || false)?;
        let run = |input| {
            Command::new("java")
                .arg(&probe)
                .arg(&path)
                .stdin(input)
                .stdout(Stdio::piped())
                .spawn()
        };
        let output = run(Stdio::null())?.wait_with_output()?;
        assert!(output.status.success());
        assert_eq!(std::str::from_utf8(&output.stdout)?.trim(), "busy");
        drop(pool);
        let mut java = run(Stdio::piped())?;
        let mut status = String::new();
        BufReader::new(java.stdout.take().unwrap()).read_line(&mut status)?;
        let attempt = WorldPool::open(paths.clone(), || false);
        java.stdin.take().unwrap().write_all(b"\n")?;
        assert!(java.wait()?.success());
        assert_eq!(status.trim(), "locked");
        assert!(matches!(attempt, Err(e) if e.is::<LockBusy>()));
        WorldPool::open(paths.clone(), || false)?;
    }
    Ok(())
}

#[test]
fn clean_rescues_do_not_pin_old_objects_but_pending_rescues_do() -> Result<()> {
    let game = tempdir()?;
    let pool = WorldPool::open(paths(game.path()), || false)?;
    let mut m = one_manifest();
    let raw = key(Kind::Raw, RAW);
    pool.put(raw, RAW, None)?;
    pool.put(key(Kind::Nbt, NBT), NBT, None)?;
    pool.publish(&m)?;
    let base = m.version()?;
    let rescue = pool
        .paths
        .dm()
        .join("rescue")
        .join(format!("{}-test", pool.paths.host()));
    stdfs::create_dir_all(rescue.join("pending-upload"))?;
    stdfs::write(rescue.join("unmarked"), b"keep")?;
    let meta = SessionMeta {
        opened_base: base,
        last_confirmed: base,
        state: SessionState::Clean,
        pending_upload: None,
    };
    pool.write_session_meta(&rescue, &meta)?;
    m.records.files.remove("a");
    m.records.files.remove("b");
    for i in 1..=100 {
        m.sequence += 1;
        m.cycle = id(100 + i);
        pool.publish(&m)?;
        pool.finish_publication(&m)?;
    }
    assert_eq!(pool.get(raw)?, RAW);
    assert_eq!(
        stdfs::read_dir(pool.paths.root().join("manifests"))?.count(),
        2
    );
    stdfs::remove_dir(rescue.join("pending-upload"))?;
    pool.finish_publication(&m)?;
    assert!(pool.get(raw).is_err());
    assert!(!pool.manifest(base).exists());
    assert_eq!(stdfs::read(rescue.join("unmarked"))?, b"keep");
    Ok(())
}

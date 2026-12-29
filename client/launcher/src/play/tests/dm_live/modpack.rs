//! Optional V2 exercise for the isolated two-client takeover scenario.
//! The live world and bundled development mods come from the normal DM fixture.
//! The pack under test supplies a small managed file that changes between Revs.
use super::{Instance, Result, Uuid, fs};
use crate::{digests, modpack_v2, play::room, tasks::Cancellation};
use anyhow::{Context, ensure};
use base64::Engine;
use rdi_modpack::{
    Content, Draft, FileEntry, Policy, Publish, Revision, Start, Status, Target, TestResult,
    Visibility,
};

const FILE: &str = "config/live-revision.txt";

pub(super) fn enabled() -> bool {
    std::env::var("RDI_DM_LIVE_MODPACK_V2").as_deref() == Ok("1")
}

async fn publish(host: &Instance, previous: Option<Revision>) -> Result<Revision> {
    let api = host.account()?;
    let cancel = Cancellation::default();
    let files = host
        .cwd
        .parent()
        .context("missing workspace")?
        .join("upload");
    fs::create_dir_all(files.join("config"))?;
    let file = files.join(FILE);
    fs::write(
        &file,
        if previous.is_none() {
            b"first".as_slice()
        } else {
            b"second".as_slice()
        },
    )?;
    let draft = Draft {
        target: match previous {
            None => Target::NewPack {
                name: "Local".into(),
                visibility: Visibility::Unlisted,
            },
            Some(r) => Target::Revision {
                modpack_id: r.modpack_id,
                version_id: r.version_id,
                expected_latest: Some(r.rev_id),
                base_rev: Some(r.rev_id),
            },
        },
        version_name: "1".into(),
        start: Start::Create,
        worlds: vec![],
        content: Content {
            mc_version: "1.21.1".into(),
            loader: "neoforge".into(),
            loader_version: "21.1.265".into(),
            items: vec![],
            files: vec![FileEntry {
                path: FILE.into(),
                policy: Policy::Managed,
                sha1: digests::hash(&file, digests::Algorithm::Sha1, &cancel)?,
                raw_size: file.metadata()?.len(),
            }],
        },
    };
    // A synthetic health report is confined to the loopback integration fixture.
    let request = Publish {
        publication_id: Uuid::now_v7(),
        metadata: None,
        test: rdi_modpack::PublicationTest::Passed(TestResult {
            test_key: draft.test_key()?,
            healthy_millis: 10_000,
        }),
        draft,
        changelog: String::new(),
        note: String::new(),
    };
    let receipt = modpack_v2::publish(&api, &request, &files, &cancel).await?;
    ensure!(receipt.status == Status::Ready, "{receipt:?}");
    println!("published {:?}", receipt.revision);
    Ok(receipt.revision)
}

async fn install(game: &mut Instance, host: Option<Uuid>, revision: Revision) -> Result<()> {
    let api = game.account()?;
    let m = modpack_v2::manifest(&api, revision, host).await?;
    let stage = game.cwd.join("live-stage");
    let task = crate::tasks::Manager::default()
        .begin("安装".into(), "live".into())
        .unwrap();
    modpack_v2::stage_with_source(&api, &m, &stage, host, &task, None).await?;
    let path =
        modpack_v2::install::install(&game.cwd.join("instances"), &m, &stage, host.is_some(), &[])?;
    ensure!(fs::read(path.join(FILE))? == b"first");
    fs::create_dir_all(game.cwd.join("config"))?;
    fs::copy(path.join(FILE), game.cwd.join(FILE))?;
    let context = room::dm_context(&room::v2_brief(&m), &m.version_name, Some(revision))?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&context)?);
    let arg = game
        .args
        .iter_mut()
        .find(|arg| arg.starts_with("-Drdi.dm.pack="))
        .context("missing pack argument")?;
    *arg = format!("-Drdi.dm.pack={encoded}");
    Ok(())
}

pub(super) async fn owner(host: &mut Instance) -> Result<()> {
    let first = publish(host, None).await?;
    ensure!(first.rev_id == 1);
    install(host, None, first).await
}

pub(super) async fn visitor(host: &Instance, guest: &mut Instance, id: Uuid) -> Result<()> {
    let api = guest.account()?;
    let pinned = api
        .dm_host(id)
        .await?
        .revision()?
        .context("host did not pin the release")?;
    ensure!(pinned.rev_id == 1);
    let updated = publish(host, Some(pinned)).await?;
    ensure!(
        updated
            == Revision {
                rev_id: 2,
                ..pinned
            }
    );
    ensure!(api.dm_host(id).await?.revision()? == Some(pinned));
    install(guest, Some(id), pinned).await?;
    println!("guest installed the pinned Rev1 after Rev2 was published");
    Ok(())
}

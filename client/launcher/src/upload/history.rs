//! Save the exact join run, even if the player subsequently discards or edits the draft.
use super::drafts::{Pack, side_name};
use super::prepare::stable_key;
use super::tester::Input;
use super::testrun::{State, Status, Target, signature};
use crate::pack_install::mods::{Mod, Side};
use anyhow::{Result, ensure};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) struct Snapshot {
    name: String,
    version: String,
    modpack_id: Option<String>,
    original: BTreeMap<String, Side>,
    declared: BTreeSet<String>,
    sources: BTreeMap<String, &'static str>,
    server_pack: bool,
}

impl Snapshot {
    pub(super) fn new(pack: &Pack, name: String, version: String, modpack_id: Option<String>) -> Self {
        Self {
            name,
            version,
            modpack_id,
            original: pack.loaded.mods.iter().map(|m| (stable_key(m), m.side)).collect(),
            declared: pack.locked.clone(),
            sources: pack.evidence.iter().map(|(key, value)| (key.clone(), value.source(None))).collect(),
            server_pack: pack.server.is_some(),
        }
    }
}

pub(super) fn record(file: &Path, input: &Input, run: u64, state: &State, mods: &[Mod], duration: Duration) -> Result<()> {
    if input.target != Target::Join || state.status != Status::Passed {
        return Ok(());
    }
    let signature = signature(mods);
    ensure!(state.signature.as_ref() == Some(&signature), "测试记录与实际Mod分端不一致");
    let snapshot = &input.history;
    let id = uuid::Uuid::now_v7().to_string();
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
    let mut db = crate::data_db::open(file)?;
    let tx = db.transaction()?;
    let inserted = tx.execute(
        "INSERT INTO mod_side_test_run
         (id, draft_id, run_number, modpack_name, modpack_id, version, mc_version, loader, mods_signature, tested_at, duration_ms)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(draft_id, run_number) DO NOTHING",
        params![
            id,
            input.draft_id,
            i64::try_from(run)?,
            snapshot.name,
            snapshot.modpack_id,
            snapshot.version,
            input.mc_label,
            input.loader.to_ascii_lowercase(),
            signature,
            now,
            i64::try_from(duration.as_millis())?
        ],
    )?;
    if inserted == 0 {
        return Ok(());
    }
    {
        let mut insert = tx.prepare(
            "INSERT INTO mod_side_history
             (run_id, platform, project_id, file_id, slug, hash, original_side, tested_side, source, reusable)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        )?;
        for m in mods {
            let key = stable_key(m);
            let original = snapshot.original.get(&key).copied();
            let (source, reusable) = if m.client_only_override || m.client_override_replaced {
                ("override", false)
            } else if snapshot.server_pack {
                ("server_pack", false)
            } else if snapshot.declared.contains(&key) {
                ("jar", false)
            } else if let Some(source @ ("local" | "master" | "manual")) = snapshot.sources.get(&key).copied() {
                (source, true)
            } else if original == Some(m.side) {
                ("initial", true)
            } else {
                ("edited", true)
            };
            let reusable =
                reusable && m.side != Side::Unknown && [&m.platform, &m.project_id, &m.file_id, &m.hash].iter().all(|v| !v.trim().is_empty());
            insert.execute(params![
                id,
                m.platform,
                m.project_id,
                m.file_id,
                m.slug,
                m.hash.to_ascii_lowercase(),
                original.map(side_name),
                side_name(m.side),
                source,
                reusable
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

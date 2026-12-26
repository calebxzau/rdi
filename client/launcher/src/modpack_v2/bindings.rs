//! Never infer that another local account has left a host from this player's list.
use super::{Client, Result, Revision, install};
use crate::{
    api::dm::Host, content_store::no_symlink_under, pack_install::tx::atomic, play::Sessions,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    path::Path,
};
use uuid::Uuid;

#[derive(Default, Serialize, Deserialize)]
struct History {
    active: Vec<Revision>,
    seen: Vec<Revision>,
}
type Accounts = BTreeMap<String, History>;

fn update(versions: &Path, account: String, hosts: &[Host]) -> Result<Accounts> {
    let active = hosts
        .iter()
        .map(Host::revision)
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let dir = versions.join(".rdi-v2");
    let file = dir.join("bindings.json");
    if active.is_empty() && !file.try_exists()? {
        return Ok(Accounts::default());
    }
    no_symlink_under(versions, &file)?;
    let guard = dir.join("bindings.lock");
    no_symlink_under(versions, &guard)?;
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(guard)?;
    lock.lock()?;
    let mut accounts: Accounts = if file.try_exists()? {
        serde_json::from_reader(File::open(&file)?)?
    } else {
        Accounts::default()
    };
    let history = accounts.entry(account).or_default();
    if history.active != active {
        for &r in &active {
            if !history.seen.contains(&r) {
                history.seen.push(r);
            }
        }
        history.active = active;
        atomic(&file, &accounts)?;
    }
    Ok(accounts)
}

pub(super) fn pinned(versions: &Path, account: String, hosts: &[Host]) -> Result<Vec<Revision>> {
    Ok(update(versions, account, hosts)?
        .into_values()
        .flat_map(|h| h.active)
        .collect())
}

fn bound(accounts: &Accounts, uid: &str, r: Revision) -> Option<bool> {
    if accounts.values().any(|a| a.active.contains(&r)) {
        return Some(true);
    }
    if accounts
        .iter()
        .any(|(id, h)| id != uid && h.seen.contains(&r))
    {
        return None;
    }
    accounts
        .get(uid)
        .filter(|a| a.seen.contains(&r))
        .map(|_| false)
}

pub(crate) async fn refresh(api: Client, sessions: Sessions, hosts: Vec<Host>) -> Result<()> {
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let versions = crate::local_packs::versions_dir();
        let uid = api.uid()?;
        let accounts = update(&versions, uid.clone(), &hosts)?;
        if accounts.is_empty() {
            return Ok(());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        for entry in fs::read_dir(&versions)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some((id, n)) = name
                .to_str()
                .and_then(|v| v.strip_prefix("v2-"))
                .and_then(|v| v.split_once("-dm-"))
            else {
                continue;
            };
            let (Ok(id), Ok(n)) = (Uuid::parse_str(id), n.parse::<i32>()) else {
                continue;
            };
            let Some(r) = accounts
                .values()
                .flat_map(|h| h.seen.iter())
                .find(|r| r.version_id == id && r.rev_id == n)
                .copied()
            else {
                continue;
            };
            let result = install::collect_dm(
                &sessions,
                &versions,
                r,
                now,
                bound(&accounts, &uid, r),
                || {
                    let fresh = runtime.block_on(api.dm_hosts())?;
                    Ok(bound(&update(&versions, uid.clone(), &fresh)?, &uid, r))
                },
            );
            if let Err(error) = result {
                tracing::debug!(%error,?r,"Retaining DM revision");
            }
        }
        Ok(())
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn another_account_cannot_clear_a_binding() {
        let rev = Revision {
            modpack_id: Uuid::now_v7(),
            version_id: Uuid::now_v7(),
            rev_id: 1,
        };
        let mut a = Accounts::from([(
            "one".into(),
            History {
                active: vec![rev],
                seen: vec![rev],
            },
        )]);
        assert_eq!(bound(&a, "two", rev), Some(true));
        a.get_mut("one").unwrap().active.clear();
        assert_eq!(bound(&a, "two", rev), None);
        assert_eq!(bound(&a, "one", rev), Some(false));
        a.insert(
            "two".into(),
            History {
                active: vec![],
                seen: vec![rev],
            },
        );
        assert_eq!(bound(&a, "one", rev), None);
    }
}

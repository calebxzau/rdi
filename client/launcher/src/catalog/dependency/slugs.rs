//! Optional project identity evidence. Read just the one-to-one slug pairs.
//! Unavailable or ambiguous mappings never imply that two projects match.
use crate::catalog::Platform;
use rusqlite::{Connection, OpenFlags};
use std::collections::{HashMap, HashSet};
use tokio::sync::OnceCell;

#[derive(Default)]
struct Pairs {
    same: HashSet<String>,
    cf: HashMap<String, String>,
    mr: HashMap<String, String>,
}

impl Pairs {
    fn read(db: &Connection) -> rusqlite::Result<Self> {
        let mut statement = db.prepare(
            "SELECT max(CASE WHEN platform = 'CURSEFORGE' THEN normalized_slug END),
                    max(CASE WHEN platform = 'MODRINTH' THEN normalized_slug END)
               FROM catalog_project
              GROUP BY mcmod_id
             HAVING count(*) = 2 AND count(DISTINCT platform) = 2",
        )?;
        let mut pairs = Self::default();
        for pair in
            statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        {
            let (cf, mr) = pair?;
            if cf == mr {
                pairs.same.insert(cf);
            } else {
                pairs.cf.insert(cf.clone(), mr.clone());
                pairs.mr.insert(mr, cf);
            }
        }
        Ok(pairs)
    }

    fn load() -> rusqlite::Result<Self> {
        let db = Connection::open_with_flags(
            super::super::catalog_path(),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        Self::read(&db)
    }
}

pub(super) async fn counterpart_slug(platform: Platform, slug: &str) -> Option<String> {
    static PAIRS: OnceCell<Pairs> = OnceCell::const_new();
    let pairs = PAIRS
        .get_or_init(|| async {
            match tokio::task::spawn_blocking(Pairs::load).await {
                Ok(Ok(pairs)) => pairs,
                Ok(Err(error)) => {
                    tracing::warn!(%error, "跨平台Mod映射不可用");
                    Pairs::default()
                }
                Err(error) => {
                    tracing::warn!(%error, "加载跨平台Mod映射失败");
                    Pairs::default()
                }
            }
        })
        .await;
    let slug = slug.to_ascii_lowercase();
    if pairs.same.contains(&slug) {
        return Some(slug);
    }
    let index = match platform {
        Platform::CurseForge => &pairs.cf,
        Platform::Modrinth => &pairs.mr,
    };
    index.get(&slug).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pairs_with_exactly_one_project_on_each_platform() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE catalog_project (mcmod_id INTEGER, platform TEXT, normalized_slug TEXT,
                                           UNIQUE (platform, normalized_slug));
             INSERT INTO catalog_project VALUES
                (1, 'CURSEFORGE', 'one'), (1, 'MODRINTH', 'uno'),
                (2, 'CURSEFORGE', 'two'), (2, 'MODRINTH', 'dos'), (2, 'MODRINTH', 'dos-fabric'),
                (3, 'CURSEFORGE', 'same'), (4, 'MODRINTH', 'same'),
                (5, 'CURSEFORGE', 'both'), (5, 'MODRINTH', 'both');",
        )
        .unwrap();
        let pairs = Pairs::read(&db).unwrap();
        assert_eq!(pairs.cf.len(), 1);
        assert_eq!(pairs.mr.len(), 1);
        assert_eq!(pairs.cf["one"], "uno");
        assert_eq!(pairs.mr["uno"], "one");
        assert_eq!(pairs.same, HashSet::from(["both".to_owned()]));
    }
}

//! Project-level CF/MR evidence. Columns share alias positions, including empty slots.
//! A shared page alone never establishes a pair, even if each side has just one slug.
use super::Platform;
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

const EMBEDDED: &[u8] = include_bytes!("../../assets/mod_slug_map.tsv.zst");
const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug)]
enum Peer {
    Paired(Box<str>),
    Candidates(Arc<[Box<str>]>),
}

#[derive(Default)]
struct Index {
    cf: HashMap<Box<str>, Peer>,
    mr: HashMap<Box<str>, Peer>,
}

impl Index {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let data = zstd::bulk::decompress(bytes, MAX_BYTES).context("解压Mod对照表失败")?;
        Self::parse(std::str::from_utf8(&data)?)
    }

    fn parse(data: &str) -> Result<Self> {
        ensure!(data.ends_with('\n'), "Mod对照表为空或缺少行尾");
        let mut index = Self::default();
        for (i, line) in data.split_terminator('\n').enumerate() {
            let (left, right) = line.split_once('\t').unwrap_or((line, line));
            let cf: Vec<_> = left.split('|').collect();
            let mr: Vec<_> = right.split('|').collect();
            ensure!(
                cf.len() == mr.len() && cf.iter().zip(&mr).all(|(a, b)| !a.is_empty() || !b.is_empty()),
                "Mod对照表第{}行别名位置不匹配",
                i + 1
            );
            Self::add(&mut index.cf, &cf, &mr).with_context(|| format!("第{}行CF", i + 1))?;
            Self::add(&mut index.mr, &mr, &cf).with_context(|| format!("第{}行MR", i + 1))?;
        }
        Ok(index)
    }

    fn add(map: &mut HashMap<Box<str>, Peer>, slugs: &[&str], other: &[&str]) -> Result<()> {
        ensure!(slugs.iter().any(|s| !s.is_empty()), "缺少平台项目");
        let candidates = LazyLock::new(|| {
            other
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| Box::<str>::from(*s))
                .collect::<Arc<[_]>>()
        });
        for (&slug, &peer) in slugs.iter().zip(other) {
            if slug.is_empty() {
                continue;
            }
            ensure!(
                slug.bytes().all(|b| b.is_ascii_graphic()
                    && !b.is_ascii_uppercase()
                    && !matches!(b, b'@' | b'|' | b'/' | b'\\')),
                "无效的slug {slug:?}"
            );
            let entry = if peer.is_empty() {
                Peer::Candidates(Arc::clone(&candidates))
            } else {
                Peer::Paired(peer.into())
            };
            ensure!(map.insert(slug.into(), entry).is_none(), "重复的slug {slug}");
        }
        Ok(())
    }

    fn lookup(&self, platform: Platform, slug: &str) -> Option<&Peer> {
        let map = match platform {
            Platform::CurseForge => &self.cf,
            Platform::Modrinth => &self.mr,
        };
        let slug = slug.trim();
        if slug.bytes().any(|b| b.is_ascii_uppercase()) {
            map.get(slug.to_ascii_lowercase().as_str())
        } else {
            map.get(slug)
        }
    }
}

static INDEX: LazyLock<Result<Index, String>> = LazyLock::new(|| {
    Index::decode(EMBEDDED).map_err(|error| {
        tracing::warn!(error = %format!("{error:#}"), "跨平台Mod对照表不可用");
        format!("{error:#}")
    })
});

pub(crate) fn validate_embedded() -> Result<()> {
    INDEX
        .as_ref()
        .map(|_| ())
        .map_err(|error| anyhow::anyhow!("内置Mod对照表无效: {error}"))
}

/// Both maps come from the same slots and reject repeated platform keys at load time.
pub(crate) fn counterpart(platform: Platform, slug: &str) -> Option<&'static str> {
    match INDEX.as_ref().ok()?.lookup(platform, slug)? {
        Peer::Paired(peer) => Some(peer),
        Peer::Candidates(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Platform::{CurseForge as Cf, Modrinth as Mr};

    #[test]
    fn embedded_pairs_are_reciprocal_and_ambiguous_aliases_stay_separate() {
        validate_embedded().unwrap();
        let index = INDEX.as_ref().unwrap();
        for (map, opposite) in [(&index.cf, Mr), (&index.mr, Cf)] {
            for (slug, entry) in map {
                match entry {
                    Peer::Paired(other) => assert_eq!(counterpart(opposite, other), Some(slug.as_ref())),
                    Peer::Candidates(others) => {
                        assert!(!others.is_empty());
                        assert!(others.iter().all(|other| index.lookup(opposite, other).is_some()));
                    }
                }
            }
        }
        assert_eq!(counterpart(Cf, " Create-Fabric "), Some("create-fabric"));
        assert_eq!(counterpart(Mr, "create"), Some("create"));
        assert_eq!(counterpart(Cf, "advanced-machines"), None);
        assert_eq!(counterpart(Mr, "advanced-machines-uuum"), None);
        assert_eq!(counterpart(Cf, "unknown/test"), None);
    }

    #[test]
    fn empty_slots_do_not_form_a_pair_and_colliding_names_are_platform_scoped() {
        let index = Index::parse("|alpha\tbeta|\nleft|two\t|two\nsame\telsewhere\nother\tsame\n").unwrap();
        let Some(Peer::Candidates(peers)) = index.lookup(Cf, "ALPHA") else {
            panic!()
        };
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].as_ref(), "beta");
        assert!(matches!(index.lookup(Mr, "beta"), Some(Peer::Candidates(_))));
        assert!(matches!(index.lookup(Cf, "left"), Some(Peer::Candidates(_))));
        for (platform, key, expected) in [(Mr, "two", "two"), (Mr, "same", "other"), (Cf, "same", "elsewhere")] {
            assert!(matches!(index.lookup(platform, key), Some(Peer::Paired(s)) if s.as_ref() == expected));
        }
    }

    #[test]
    fn malformed_or_oversized_data_never_produces_a_partial_index() {
        for text in [
            "",
            "a",
            "a\n\n",
            "\tfoo\n",
            "a|b\tc\n",
            "a|\tx|\n",
            "a\tb\tc\n",
            "x\nx\ty\n",
            "a\tb\nc\tb\n",
            "x@\n",
            "a/b\n",
            "a b\n",
            "A\n",
            "x\r\n",
        ] {
            assert!(Index::parse(text).is_err(), "{text:?}");
        }
        assert!(Index::decode(&EMBEDDED[..EMBEDDED.len() - 1]).is_err());
        let oversized = zstd::bulk::compress(&vec![b'x'; MAX_BYTES + 1], 1).unwrap();
        assert!(Index::decode(&oversized).is_err());
    }
}

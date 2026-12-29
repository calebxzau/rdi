use crate::{
    Content, DEFAULT_BYTES, MAX_FILES, Revision, Status,
    manifest::{digest, lower_hex},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    #[default]
    Listed,
    Unlisted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "operation",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Target {
    NewPack {
        name: String,
        #[serde(default)]
        visibility: Visibility,
    },
    NewVersion {
        modpack_id: Uuid,
    },
    Revision {
        modpack_id: Uuid,
        version_id: Uuid,
        expected_latest: Option<i32>,
        base_rev: Option<i32>,
    },
}

/// A name collision can be resolved on the same draft. No authorization to
/// revise is implied until the server checks the explicitly selected revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetCheck {
    Available,
    RevisionRequired,
}

impl Target {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::NewPack { name, .. } => ensure!(!name.trim().is_empty(), "包名不能为空"),
            Self::NewVersion { modpack_id } => {
                ensure!(modpack_id.get_version_num() == 7, "整合包标识无效")
            }
            Self::Revision {
                modpack_id,
                version_id,
                expected_latest,
                base_rev,
            } => {
                Revision {
                    modpack_id: *modpack_id,
                    version_id: *version_id,
                    rev_id: expected_latest.unwrap_or(1),
                }
                .validate()?;
                ensure!(base_rev.is_none_or(|id| id > 0), "无效的基线修订");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum Start {
    Create,
    Bundled { directory: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Draft {
    pub target: Target,
    pub version_name: String,
    pub start: Start,
    pub worlds: Vec<String>,
    pub content: Content,
}

impl Draft {
    pub fn validate(&self, max_bytes: u64) -> Result<()> {
        ensure!(!self.version_name.trim().is_empty(), "版本名不能为空");
        self.target.validate()?;
        self.content.check(max_bytes, &self.worlds)?;
        if let Start::Bundled { directory } = &self.start {
            ensure!(
                self.worlds.contains(directory),
                "指定的作者预制地图未包含在清单中"
            );
        }
        Ok(())
    }

    pub fn test_key(&self) -> Result<String> {
        let mut worlds = self.worlds.iter().collect::<Vec<_>>();
        worlds.sort_unstable();
        let mut target = self.target.clone();
        if let Target::NewPack { visibility, .. } = &mut target {
            *visibility = Visibility::Listed;
        }
        digest(&(
            "singleplayer",
            target,
            &self.version_name,
            &self.start,
            worlds,
            self.content.fingerprint()?,
        ))
    }
}

pub const HEALTHY_FOR: Duration = Duration::from_secs(10);

/// One observation per heartbeat. A missing heartbeat breaks the interval even
/// when both of the observations surrounding the gap were healthy.
#[derive(Default)]
pub struct WorldHealth {
    previous: Option<(Duration, u64)>,
    since: Option<Duration>,
}

impl WorldHealth {
    pub fn observe(
        &mut self,
        now: Duration,
        in_target_world: bool,
        responding: bool,
        tick: Option<u64>,
    ) -> Duration {
        let Some(tick) = tick.filter(|_| in_target_world && responding) else {
            *self = Self::default();
            return Duration::ZERO;
        };
        let prev = self.previous.replace((now, tick));
        match prev {
            Some((time, old))
                if tick > old && now > time && now - time <= Duration::from_secs(2) =>
            {
                now - *self.since.get_or_insert(time)
            }
            _ => {
                self.since = Some(now);
                Duration::ZERO
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TestResult {
    pub test_key: String,
    pub healthy_millis: u64,
}

/// Keep the original result object on the wire. A waiver is explicit and
/// carries no fabricated test key or elapsed time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PublicationTest {
    Skipped,
    #[serde(untagged)]
    Passed(TestResult),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Publish {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<crate::PackInfo>,
    pub publication_id: Uuid,
    pub draft: Draft,
    pub test: PublicationTest,
    pub changelog: String,
    pub note: String,
}

impl Publish {
    /// A client test is evidence of a matching local run, never authorization.
    pub fn check(&self, max_bytes: u64) -> Result<()> {
        self.check_for_player(max_bytes, false)
    }

    pub fn check_for_player(&self, max_bytes: u64, is_dav: bool) -> Result<()> {
        ensure!(
            self.publication_id.get_version_num() == 7,
            "发布标识必须为UUIDv7"
        );
        self.draft.validate(max_bytes)?;
        if let Some(info) = &self.metadata {
            ensure!(
                matches!(self.draft.target, Target::NewPack { .. }) && info.name.is_none(),
                "仅建包时可随发布提交资料，包名由发布目标指定"
            );
            info.check()?;
        }
        match &self.test {
            PublicationTest::Skipped => ensure!(is_dav, "仅davickk可跳过整合包测试"),
            PublicationTest::Passed(test) => ensure!(
                u128::from(test.healthy_millis) >= HEALTHY_FOR.as_millis()
                    && test.test_key == self.draft.test_key()?,
                "请按当前草稿重新完成单人世界测试"
            ),
        }
        Ok(())
    }

    pub fn fingerprint(&self) -> Result<String> {
        self.draft
            .publication_fingerprint(self.metadata.as_ref(), &self.changelog, &self.note)
    }

    pub fn preflight(&self) -> Result<Preflight> {
        self.draft.preflight(
            self.publication_id,
            self.metadata.as_ref(),
            &self.changelog,
            &self.note,
        )
    }
}

impl Draft {
    fn publication_fingerprint(
        &self,
        metadata: Option<&crate::PackInfo>,
        changelog: &str,
        note: &str,
    ) -> Result<String> {
        let content = (self.test_key()?, &self.target, changelog, note);
        match metadata {
            None => digest(&content),
            Some(info) => digest(&(content, info)),
        }
    }

    /// The caller can request a larger allowance before starting Minecraft.
    pub fn preflight(
        &self,
        publication_id: Uuid,
        metadata: Option<&crate::PackInfo>,
        changelog: &str,
        note: &str,
    ) -> Result<Preflight> {
        Ok(Preflight {
            publication_id,
            target: self.target.clone(),
            version_name: self.version_name.clone(),
            fingerprint: self.publication_fingerprint(metadata, changelog, note)?,
            files: self
                .content
                .files
                .iter()
                .map(|f| (f.sha1.clone(), f.raw_size))
                .collect(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preflight {
    pub publication_id: Uuid,
    pub target: Target,
    pub version_name: String,
    pub fingerprint: String,
    pub files: Vec<(String, u64)>,
}

impl Preflight {
    /// Count all installation paths before deduplication. No client-supplied limit.
    pub fn unique_files(&self, approved_bytes: Option<u64>) -> Result<BTreeMap<&str, u64>> {
        ensure!(
            self.publication_id.get_version_num() == 7
                && !self.version_name.trim().is_empty()
                && lower_hex(&self.fingerprint, 40),
            "预检目标无效"
        );
        self.target.validate()?;
        ensure!(self.files.len() <= MAX_FILES, "覆盖文件数量超过上限");
        let mut total = 0u64;
        let mut files = BTreeMap::new();
        for (sha1, size) in &self.files {
            ensure!(lower_hex(sha1, 40), "覆盖文件摘要无效");
            total = total
                .checked_add(*size)
                .ok_or_else(|| anyhow::anyhow!("覆盖文件总大小溢出"))?;
            if let Some(old) = files.insert(sha1.as_str(), *size) {
                ensure!(old == *size, "相同Blob的大小不一致");
            }
        }
        ensure!(
            total <= approved_bytes.unwrap_or(DEFAULT_BYTES) && total <= i64::MAX as u64,
            "覆盖文件总大小{total}超过上限"
        );
        Ok(files)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub publication_id: Uuid,
    pub revision: Revision,
    pub status: Status,
    pub fail_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PreflightResult {
    Upload { missing: Vec<String> },
    Submitted { receipt: Receipt },
}

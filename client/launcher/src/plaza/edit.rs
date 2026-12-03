//! Version mod management on the plaza version page, for the version's uploader, the pack's author
//! and davickk (Compose `ModpackVersionInfoViewModel` and `ModpackVersionEditScreen`). The rules
//! here have no UI; `Plaza` applies them.
use crate::pack_install::mods::{Mod, Side};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{cmp::Ordering, io::Read, path::Path};

/// `REBUILD_MONITOR_INTERVAL_MS`, `MAX_REBUILD_MONITOR_POLLS` and `MAX_REBUILD_MONITOR_FAILURES`.
pub const MONITOR_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1_500);
pub const MONITOR_POLLS: u32 = 40;
pub const MONITOR_FAILURES: u32 = 3;

/// Kotlin `ModRef`: one mod of a version, for the batch delete.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModRef {
    pub project_id: String,
    pub file_id: String,
}
impl ModRef {
    pub fn of(m: &Mod) -> Self {
        Self { project_id: m.project_id.clone(), file_id: m.file_id.clone() }
    }
}

/// Kotlin `ModBatchReplaceItem`: the mod at (projectId, fileId) becomes `mod`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceItem {
    pub project_id: String,
    pub file_id: String,
    #[serde(rename = "mod")]
    pub replacement: Mod,
}

/// `modpack/{id}/version/{name}/mods/batch`.
pub fn batch_path(pack: &str, version: &str) -> String {
    format!("/modpack/{pack}/version/{}/mods/batch", crate::pack_install::encode_segment(version))
}
/// `modpack/{id}/version/{name}`, for 删除版本.
pub fn version_path(pack: &str, version: &str) -> String {
    format!("/modpack/{pack}/version/{}", crate::pack_install::encode_segment(version))
}

/// `versionModIdentity`: the slug, or the project id when the mod has none.
pub fn identity(m: &Mod) -> String {
    let slug = m.normalized_slug();
    if slug.is_empty() { m.project_id.trim().to_lowercase() } else { slug }
}

/// `displaySlugOrProject`.
fn display_name(m: &Mod) -> &str {
    if m.slug.trim().is_empty() { m.project_id.trim() } else { m.slug.trim() }
}

/// What `filterVersionModsForAdding` keeps and why it drops the rest.
#[derive(Debug, Default, PartialEq)]
pub struct AddFilter {
    pub accepted: Vec<Mod>,
    pub rejected: Vec<String>,
}

/// `filterVersionModsForAdding` after `matchFiles` turned unknown sides into 双端: a mod the
/// version already has, or one picked twice, is dropped with a reason.
pub fn filter_for_adding(candidates: Vec<Mod>, existing: &[Mod]) -> AddFilter {
    let existing: std::collections::HashSet<String> =
        existing.iter().map(identity).filter(|k| !k.is_empty()).collect();
    let mut pending = std::collections::HashSet::new();
    let mut out = AddFilter::default();
    for mut m in candidates {
        if m.side == Side::Unknown {
            m.side = Side::Both;
        }
        let key = identity(&m);
        if key.is_empty() {
            out.accepted.push(m);
        } else if existing.contains(&key) {
            out.rejected.push(format!("{}：版本中已存在同名Mod", display_name(&m)));
        } else if !pending.insert(key) {
            out.rejected.push(format!("{}：本次选择中已有同名Mod", display_name(&m)));
        } else {
            out.accepted.push(m);
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.rejected.retain(|r| seen.insert(r.clone()));
    out
}

/// One mod in 批量编辑 (`EditableVersionModState`): the raw fields, as typed.
#[derive(Clone, Debug, PartialEq)]
pub struct EditState {
    pub original_project_id: String,
    pub original_file_id: String,
    pub name: String,
    pub platform: String,
    pub project_id: String,
    pub slug: String,
    pub file_id: String,
    pub hash: String,
    /// One URL per line.
    pub urls: String,
    pub side: Side,
}
impl EditState {
    pub fn new(m: &Mod, name: String) -> Self {
        Self {
            original_project_id: m.project_id.clone(),
            original_file_id: m.file_id.clone(),
            name,
            platform: m.platform.clone(),
            project_id: m.project_id.clone(),
            slug: m.slug.clone(),
            file_id: m.file_id.clone(),
            hash: m.hash.clone(),
            urls: m.download_urls.join("\n"),
            side: m.side,
        }
    }
    /// The dialog's field names; an unknown field or side is ignored.
    pub fn set(&mut self, field: &str, value: &str) {
        match field {
            "platform" => self.platform = value.into(),
            "projectId" => self.project_id = value.into(),
            "slug" => self.slug = value.into(),
            "fileId" => self.file_id = value.into(),
            "hash" => self.hash = value.into(),
            "urls" => self.urls = value.into(),
            "side" => {
                if let Some(side) = side_from_key(value) {
                    self.side = side;
                }
            }
            _ => {}
        }
    }
    /// `toBatchReplaceItem`: trimmed fields, a lower-case platform and none of them blank. The
    /// replacement starts without the client override flags, as in Compose.
    pub fn replace_item(&self) -> Result<ReplaceItem> {
        let platform = self.platform.trim().to_lowercase();
        let (project_id, slug, file_id, hash) = (self.project_id.trim(), self.slug.trim(), self.file_id.trim(), self.hash.trim());
        ensure!(!platform.is_empty(), "platform不能为空");
        ensure!(!project_id.is_empty(), "projectId不能为空");
        ensure!(!slug.is_empty(), "slug不能为空");
        ensure!(!file_id.is_empty(), "fileId不能为空");
        ensure!(!hash.is_empty(), "hash不能为空");
        Ok(ReplaceItem {
            project_id: self.original_project_id.clone(),
            file_id: self.original_file_id.clone(),
            replacement: Mod {
                platform,
                project_id: project_id.into(),
                slug: slug.into(),
                file_id: file_id.into(),
                hash: hash.into(),
                side: self.side,
                download_urls: self.urls.lines().map(str::trim).filter(|l| !l.is_empty()).map(Into::into).collect(),
                client_only_override: false,
                client_override_replaced: false,
            },
        })
    }
}

/// The wire names of `Mod.Side`, which the dialogs pass around.
pub fn side_key(side: Side) -> &'static str {
    match side {
        Side::Client => "CLIENT",
        Side::Server => "SERVER",
        Side::Both => "BOTH",
        Side::Unknown => "UNKNOWN",
    }
}
pub fn side_from_key(key: &str) -> Option<Side> {
    [Side::Client, Side::Server, Side::Both, Side::Unknown].into_iter().find(|s| side_key(*s) == key)
}
/// The side chip of the add dialog goes 客户端 → 服务端 → 双端 → 客户端.
pub fn next_side(side: Side) -> Side {
    match side {
        Side::Client => Side::Server,
        Side::Server => Side::Both,
        Side::Both | Side::Unknown => Side::Client,
    }
}

/// `versionStatusText` for a manager; players keep the plaza's own wording.
pub fn manager_status(status: &str, pending: bool) -> &'static str {
    if pending {
        return "重构提交中";
    }
    match status {
        "OK" => "可编辑",
        "FAIL" => "构建失败，可重构",
        "WAIT" => "等待构建中",
        "BUILDING" => "构建中",
        _ => "未加载",
    }
}

/// Why the mods cannot change now, or "" when they can (`canMutate` with its hint lines).
pub fn lock_note(status: &str, pending: bool) -> &'static str {
    if pending {
        "重构请求处理中，暂时不能增删改Mod。"
    } else if status == "WAIT" || status == "BUILDING" {
        "当前版本正在重构，暂时不能增删改Mod。等状态回到可编辑后再操作。"
    } else {
        ""
    }
}

/// `VersionRebuildLifecycle`: after 重构 the page stays locked until the server has been seen
/// building and then done.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rebuild {
    #[default]
    Idle,
    AwaitingBusy,
    ObservedBusy,
}
impl Rebuild {
    pub fn pending(self) -> bool {
        self != Self::Idle
    }
    /// `transitionVersionRebuildLifecycle`.
    pub fn next(self, status: &str) -> Self {
        let busy = status == "WAIT" || status == "BUILDING";
        match (self, busy) {
            (Self::Idle, _) => Self::Idle,
            (Self::AwaitingBusy, true) | (Self::ObservedBusy, true) => Self::ObservedBusy,
            (Self::AwaitingBusy, false) => Self::AwaitingBusy,
            (Self::ObservedBusy, false) => Self::Idle,
        }
    }
}

/// `validateHostExtraModsForMcVersion` for one jar: `None` when it may go into a `minecraft`
/// pack (or does not say), else why not. Jars without a (NeoForge) mods.toml pass, as in Compose.
pub fn minecraft_mismatch(path: &Path, minecraft: &str) -> Option<String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ranges = (|| -> Result<Vec<String>> {
        let Some(raw) = mods_toml(path)? else { return Ok(vec![]) };
        let invalid = invalid_ranges(&raw, minecraft)?;
        Ok(invalid)
    })();
    match ranges {
        Ok(invalid) if invalid.is_empty() => None,
        Ok(invalid) => Some(format!("{name}: 需要MC版本{}，当前整合包是{minecraft}", invalid.join(" 或 "))),
        Err(error) => Some(format!("{name}: 读取mods.toml失败，无法确认支持的MC版本({error})")),
    }
}

/// `readNeoForgeConfig`: NeoForge's file before Forge's; `None` when the jar has neither.
fn mods_toml(path: &Path) -> Result<Option<String>> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)?;
    for name in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        if let Ok(entry) = zip.by_name(name) {
            let mut raw = String::new();
            entry.take(1024 * 1024).read_to_string(&mut raw)?;
            return Ok(Some(raw));
        }
    }
    Ok(None)
}

/// `findInvalidMinecraftVersionRanges`: the `minecraft` version ranges of the declared mods that
/// leave `minecraft` out. A range that does not parse counts as the only invalid one.
fn invalid_ranges(raw: &str, minecraft: &str) -> Result<Vec<String>> {
    let table: toml::Table = toml::from_str(raw)?;
    let mods = table.get("mods").and_then(toml::Value::as_array).cloned().unwrap_or_default();
    let dependencies = table.get("dependencies").and_then(toml::Value::as_table);
    let mut invalid: Vec<String> = Vec::new();
    for entry in &mods {
        let Some(id) = entry.get("modId").and_then(toml::Value::as_str).map(str::trim).filter(|id| !id.is_empty()) else {
            continue;
        };
        let Some(list) = dependencies
            .and_then(|deps| deps.iter().find(|(key, _)| key.eq_ignore_ascii_case(id)))
            .and_then(|(_, value)| value.as_array())
        else {
            continue;
        };
        for dependency in list {
            let is_minecraft = dependency.get("modId").and_then(toml::Value::as_str).is_some_and(|m| m.eq_ignore_ascii_case("minecraft"));
            let range = dependency.get("versionRange").and_then(toml::Value::as_str).map(str::trim).unwrap_or_default();
            if !is_minecraft || range.is_empty() {
                continue;
            }
            match range_contains(range, minecraft) {
                None => return Ok(vec![range.to_owned()]),
                Some(false) if !invalid.iter().any(|r| r == range) => invalid.push(range.to_owned()),
                _ => {}
            }
        }
    }
    Ok(invalid)
}

/// Maven `VersionRange.containsVersion`: `None` when the spec does not parse. A bare version is
/// only a recommendation and allows every version, as in Maven.
pub fn range_contains(spec: &str, version: &str) -> Option<bool> {
    let spec = spec.trim();
    if !spec.starts_with(['[', '(']) {
        return (!spec.is_empty() && !spec.contains([',', '[', ']', '(', ')'])).then_some(true);
    }
    let mut rest = spec;
    let mut contains = false;
    while !rest.is_empty() {
        let open = rest.chars().next()?;
        let close_at = rest.find([']', ')'])?;
        let close = rest[close_at..].chars().next()?;
        let body = &rest[1..close_at];
        let (lower, upper) = match body.split_once(',') {
            Some((lower, upper)) => (lower.trim(), upper.trim()),
            // `[1.20.1]` is exactly that version; `(1.20.1)` means nothing in Maven.
            None if open == '[' && close == ']' && !body.trim().is_empty() => (body.trim(), body.trim()),
            None => return None,
        };
        if upper.contains(',') {
            return None;
        }
        let above = lower.is_empty()
            || match compare_versions(version, lower) {
                Ordering::Greater => true,
                Ordering::Equal => open == '[',
                Ordering::Less => false,
            };
        let below = upper.is_empty()
            || match compare_versions(version, upper) {
                Ordering::Less => true,
                Ordering::Equal => close == ']',
                Ordering::Greater => false,
            };
        contains |= above && below;
        rest = rest[close_at + 1..].trim_start();
        if let Some(next) = rest.strip_prefix(',') {
            rest = next.trim_start();
            if rest.is_empty() {
                return None;
            }
        } else if !rest.is_empty() {
            return None;
        }
    }
    Some(contains)
}

/// Numeric parts compare as numbers and missing ones as 0, so 1.20 equals 1.20.0; other parts
/// compare as text. Close enough to Maven's `ComparableVersion` for Minecraft versions.
fn compare_versions(left: &str, right: &str) -> Ordering {
    let parts = |v: &str| v.split(['.', '-', '_']).map(str::to_owned).collect::<Vec<_>>();
    let (left, right) = (parts(left.trim()), parts(right.trim()));
    for i in 0..left.len().max(right.len()) {
        let (a, b) = (left.get(i).map_or("0", String::as_str), right.get(i).map_or("0", String::as_str));
        let order = match (a.parse::<u64>(), b.parse::<u64>()) {
            (Ok(a), Ok(b)) => a.cmp(&b),
            // A qualifier such as `pre1` comes before the release it qualifies.
            (Ok(_), Err(_)) => Ordering::Greater,
            (Err(_), Ok(_)) => Ordering::Less,
            (Err(_), Err(_)) => a.to_lowercase().cmp(&b.to_lowercase()),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

/// `matchHostExtraModFiles`: the jars that suit the pack's Minecraft version, matched on
/// Modrinth then CurseForge as the upload does; returns the mods and why the other jars cannot
/// be added. Blocks, so it runs on a blocking thread. The version page and the launcher MCP
/// (`modpack_version_mod_add`) use it.
pub fn match_jars(
    runtime: &tokio::runtime::Handle,
    catalog: &std::sync::Arc<crate::catalog::Catalog>,
    paths: &[std::path::PathBuf],
    minecraft: &str,
    phase: &(dyn Fn(String) + Sync),
) -> Result<(Vec<Mod>, Vec<String>)> {
    let mut rejected = Vec::new();
    let mut compatible = Vec::new();
    for path in paths {
        match minecraft_mismatch(path, minecraft) {
            Some(reason) => rejected.push(reason),
            None => compatible.push(path.clone()),
        }
    }
    if compatible.is_empty() {
        return Ok((vec![], rejected));
    }
    phase("正在读取mod信息，请稍等一分钟".into());
    let progress = |p: crate::upload::reader::Progress| match p {
        crate::upload::reader::Progress::Phase(text) => phase(text),
        crate::upload::reader::Progress::Percent(..) => {}
        crate::upload::reader::Progress::Warn(text) => tracing::warn!(warning = %text, "匹配Mod警告"),
    };
    let slugs = |asked: &std::collections::BTreeSet<String>| -> std::collections::BTreeMap<String, String> { crate::upload::manifest::catalog_mr_slugs(catalog, asked) };
    let ctx = crate::upload::reader::Context {
        runtime: runtime.clone(),
        platforms: crate::upload::platform::Platforms::new(catalog.transport()),
        work_dir: std::env::temp_dir(),
        cancel: Default::default(),
        progress: &progress,
        mr_slugs: &slugs,
    };
    let (found, unmatched) = crate::upload::reader::match_jars(&ctx, &compatible)?;
    for path in unmatched {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        rejected.push(format!("{name}: 没有在Modrinth或CurseForge上找到对应信息"));
    }
    Ok((found, rejected))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(platform: &str, project: &str, slug: &str, side: Side) -> Mod {
        Mod {
            platform: platform.into(),
            project_id: project.into(),
            slug: slug.into(),
            file_id: format!("{project}-file"),
            hash: format!("{project}-hash"),
            side,
            download_urls: vec![],
            client_only_override: false,
            client_override_replaced: false,
        }
    }

    #[test]
    fn adding_drops_mods_the_version_has_and_repeats() {
        let existing = [m("cf", "1", "JEI", Side::Both), m("mr", "AbC", "", Side::Both)];
        let picked = vec![
            m("mr", "9", " jei ", Side::Both),
            m("cf", "abc", "", Side::Client),
            m("cf", "2", "sodium", Side::Unknown),
            m("mr", "3", "Sodium", Side::Client),
            m("mr", "4", "", Side::Client),
            m("cf", "", "", Side::Server),
        ];
        let out = filter_for_adding(picked, &existing);
        assert_eq!(out.accepted.iter().map(|m| m.project_id.as_str()).collect::<Vec<_>>(), ["2", "4", ""]);
        // An unknown side becomes 双端 before it is kept.
        assert_eq!(out.accepted[0].side, Side::Both);
        assert_eq!(out.rejected, ["jei：版本中已存在同名Mod", "abc：版本中已存在同名Mod", "Sodium：本次选择中已有同名Mod"]);
    }

    #[test]
    fn batch_bodies_use_the_server_field_names() {
        let item = ReplaceItem { project_id: "1".into(), file_id: "2".into(), replacement: m("cf", "1", "jei", Side::Client) };
        let json = serde_json::to_value(vec![item]).unwrap();
        assert_eq!(json[0]["projectId"], "1");
        assert_eq!(json[0]["fileId"], "2");
        assert_eq!(json[0]["mod"]["slug"], "jei");
        assert_eq!(json[0]["mod"]["side"], "CLIENT");
        assert_eq!(serde_json::to_value(vec![ModRef::of(&m("mr", "7", "x", Side::Both))]).unwrap(), serde_json::json!([{"projectId":"7","fileId":"7-file"}]));
        assert_eq!(batch_path("p1", "1.0 beta"), "/modpack/p1/version/1.0%20beta/mods/batch");
        assert_eq!(version_path("p1", "2.0"), "/modpack/p1/version/2.0");
    }

    #[test]
    fn edits_are_trimmed_checked_and_keep_the_original_reference() {
        let original = Mod { download_urls: vec!["https://a".into()], client_only_override: true, ..m("cf", "1", "jei", Side::Both) };
        let mut edit = EditState::new(&original, "JEI".into());
        assert_eq!(edit.urls, "https://a");
        edit.set("platform", " MR ");
        edit.set("projectId", " 9 ");
        edit.set("urls", "https://b\n\n  https://c  \n");
        edit.set("side", "SERVER");
        edit.set("side", "nonsense");
        let item = edit.replace_item().unwrap();
        assert_eq!((item.project_id.as_str(), item.file_id.as_str()), ("1", "1-file"));
        assert_eq!(item.replacement.platform, "mr");
        assert_eq!(item.replacement.project_id, "9");
        assert_eq!(item.replacement.side, Side::Server);
        assert_eq!(item.replacement.download_urls, ["https://b", "https://c"]);
        assert!(!item.replacement.client_only_override);
        edit.set("hash", "   ");
        assert_eq!(edit.replace_item().unwrap_err().to_string(), "hash不能为空");
    }

    #[test]
    fn status_lock_and_rebuild_follow_compose() {
        assert_eq!(manager_status("OK", false), "可编辑");
        assert_eq!(manager_status("FAIL", false), "构建失败，可重构");
        assert_eq!(manager_status("OK", true), "重构提交中");
        assert_eq!(lock_note("OK", false), "");
        assert!(lock_note("BUILDING", false).starts_with("当前版本正在重构"));
        assert!(lock_note("OK", true).starts_with("重构请求处理中"));
        // Locked until the server was seen busy and then done, whichever way it ended.
        let seen = Rebuild::AwaitingBusy.next("OK");
        assert_eq!(seen, Rebuild::AwaitingBusy);
        let busy = seen.next("WAIT").next("BUILDING");
        assert_eq!(busy, Rebuild::ObservedBusy);
        assert_eq!(busy.next("FAIL"), Rebuild::Idle);
        assert!(!Rebuild::Idle.next("BUILDING").pending());
        assert_eq!(next_side(Side::Client), Side::Server);
        assert_eq!(next_side(Side::Unknown), Side::Client);
        assert_eq!(side_from_key(side_key(Side::Both)), Some(Side::Both));
    }

    #[test]
    fn version_ranges_follow_maven() {
        assert_eq!(range_contains("[1.20.1,1.21)", "1.20.1"), Some(true));
        assert_eq!(range_contains("[1.20.1,1.21)", "1.21"), Some(false));
        assert_eq!(range_contains("[1.20,1.20.1]", "1.20.1"), Some(true));
        assert_eq!(range_contains("(1.20.1,)", "1.20.1"), Some(false));
        assert_eq!(range_contains("[1.21.1]", "1.21.1"), Some(true));
        assert_eq!(range_contains("[1.21.1]", "1.21"), Some(false));
        assert_eq!(range_contains("[1.19,1.20),[1.21,)", "1.21.1"), Some(true));
        assert_eq!(range_contains("[1.20,1.20.1]", "1.20"), Some(true));
        // A bare version only recommends one.
        assert_eq!(range_contains("1.20.1", "1.21.1"), Some(true));
        assert_eq!(range_contains("[1.20", "1.20"), None);
        assert_eq!(range_contains("[1.20,1.21),", "1.20"), None);
        assert_eq!(range_contains("[1.21-pre1,)", "1.21"), Some(true));
    }

    #[test]
    fn mods_toml_ranges_are_checked_per_declared_mod() {
        let raw = r#"
modLoader="javafml"
[[mods]]
modId="alpha"
[[dependencies.Alpha]]
modId="minecraft"
versionRange="[1.21,1.22)"
[[dependencies.Alpha]]
modId="neoforge"
versionRange="[21,)"
[[mods]]
modId="beta"
[[dependencies.beta]]
modId="minecraft"
versionRange="[1.20.1,1.21)"
"#;
        assert_eq!(invalid_ranges(raw, "1.20.1").unwrap(), ["[1.21,1.22)"]);
        assert_eq!(invalid_ranges(raw, "1.21.1").unwrap(), ["[1.20.1,1.21)"]);
        let broken = "[[mods]]\nmodId=\"a\"\n[[dependencies.a]]\nmodId=\"minecraft\"\nversionRange=\"[1.21\"\n";
        assert_eq!(invalid_ranges(broken, "1.21.1").unwrap(), ["[1.21"]);
        assert!(invalid_ranges("not toml = = =", "1.21.1").is_err());
    }

    #[test]
    fn jars_without_mods_toml_pass_and_unreadable_ones_are_named() {
        let dir = crate::test_dir::TestDir::new("plaza-edit-jar");
        let fabric = dir.join("fabric.jar");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&fabric).unwrap());
            zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, b"{}").unwrap();
            zip.finish().unwrap();
        }
        assert_eq!(minecraft_mismatch(&fabric, "1.21.1"), None);
        let forge = dir.join("old.jar");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&forge).unwrap());
            zip.start_file("META-INF/mods.toml", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, b"[[mods]]\nmodId=\"old\"\n[[dependencies.old]]\nmodId=\"minecraft\"\nversionRange=\"[1.20.1,1.21)\"\n").unwrap();
            zip.finish().unwrap();
        }
        assert_eq!(minecraft_mismatch(&forge, "1.21.1").unwrap(), "old.jar: 需要MC版本[1.20.1,1.21)，当前整合包是1.21.1");
        let junk = dir.join("junk.jar");
        std::fs::write(&junk, b"not a zip").unwrap();
        assert!(minecraft_mismatch(&junk, "1.21.1").unwrap().starts_with("junk.jar: 读取mods.toml失败"));
    }
}

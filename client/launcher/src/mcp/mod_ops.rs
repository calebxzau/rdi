//! Mod selectors and fields shared by published versions and local upload drafts.
use crate::{pack_install::mods::Mod, plaza::edit, upload::drafts::parse_side};
use anyhow::{Context as _, Result, ensure};
use serde_json::Value;

pub(super) fn resolve(mods: &[Mod], wanted: &[String], id: fn(&Mod) -> String) -> Result<Vec<usize>> {
    let mut found = Vec::new();
    let mut problems = Vec::new();
    for name in wanted {
        let name = name.trim();
        let by_id: Vec<usize> = (0..mods.len()).filter(|i| id(&mods[*i]).eq_ignore_ascii_case(name)).collect();
        let candidates = if by_id.is_empty() {
            (0..mods.len())
                .filter(|i| mods[*i].slug.trim().eq_ignore_ascii_case(name))
                .collect()
        } else {
            by_id
        };
        match candidates.as_slice() {
            [] => problems.push(format!("找不到Mod：{name}")),
            [index] if found.contains(index) => problems.push(format!("Mod重复：{name}")),
            [index] => found.push(*index),
            _ => problems.push(format!("有多个Mod叫{name}，请用id指定")),
        }
    }
    ensure!(problems.is_empty(), "{}", problems.join("；"));
    ensure!(!found.is_empty(), "没有指定Mod");
    Ok(found)
}

pub(super) fn replacement(m: &Mod, name: &str, change: &Value) -> Result<edit::ReplaceItem> {
    let mut state = edit::EditState::new(m, name.to_owned());
    let mut touched = false;
    for (field, key) in [
        ("platform", "platform"),
        ("project_id", "projectId"),
        ("slug", "slug"),
        ("file_id", "fileId"),
        ("hash", "hash"),
    ] {
        if let Some(value) = change.get(field).filter(|v| !v.is_null()) {
            state.set(key, value.as_str().with_context(|| format!("{field}必须是字符串"))?);
            touched = true;
        }
    }
    if let Some(urls) = change.get("urls").filter(|v| !v.is_null()) {
        let urls = urls.as_array().context("urls必须是字符串数组")?;
        state.urls = urls
            .iter()
            .map(|u| u.as_str().map(str::trim).context("urls必须是字符串数组"))
            .collect::<Result<Vec<_>>>()?
            .join("\n");
        touched = true;
    }
    if let Some(side) = change.get("side").filter(|v| !v.is_null()) {
        state.side = parse_side(side.as_str().context("side必须是字符串")?)?;
        touched = true;
    }
    ensure!(touched, "{}没有要修改的内容", name);
    state.replace_item().with_context(|| format!("{}的修改无效", name))
}

pub(super) fn check_jar(path: &std::path::Path) -> Result<()> {
    ensure!(path.is_absolute(), "请提供jar文件的完整路径：{}", path.display());
    ensure!(
        path.extension().is_some_and(|e| e.eq_ignore_ascii_case("jar")),
        "不是jar文件：{}",
        path.display()
    );
    ensure!(path.is_file(), "找不到文件：{}", path.display());
    Ok(())
}

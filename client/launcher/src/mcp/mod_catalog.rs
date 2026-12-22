use super::tools::{Context, install_deps, string_arg};
use crate::{
    catalog::{self, Channel, FileRequest, Platform, ProjectRef, Target},
    digests::Algorithm,
    pack_install::mods::Mod,
};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};

fn project(platform: &str, id: &str) -> Result<ProjectRef> {
    let platform = match platform {
        "mr" => Platform::Modrinth,
        "cf" => Platform::CurseForge,
        _ => bail!("仅支持mr和cf"),
    };
    ensure!(
        !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric()),
        "无效的项目ID"
    );
    Ok(ProjectRef {
        platform,
        id: id.into(),
    })
}
pub fn target(mc: &str, loader: &str) -> Target {
    Target {
        minecraft: mc.to_owned(),
        loader: loader.to_owned(),
    }
}
fn compatible(file: &catalog::File, p: &ProjectRef, t: &Target) -> bool {
    file.project == *p
        && file.reference.platform == p.platform
        && file.minecraft.contains(&t.minecraft)
        && file
            .loaders
            .iter()
            .any(|l| l.eq_ignore_ascii_case(&t.loader))
        && file.filename.to_ascii_lowercase().ends_with(".jar")
}
async fn files(
    cat: &catalog::Catalog,
    p: &ProjectRef,
    t: Target,
    version: Option<&str>,
) -> Result<Vec<catalog::File>> {
    let mut matched = cat.get_mods(std::slice::from_ref(p)).await?;
    let item = matched.value.remove(p).context("未找到目标项目")?;
    let mut request = FileRequest {
        item,
        target: t,
        channels: vec![Channel::Release, Channel::Beta, Channel::Alpha],
        page_size: 50,
        cursor: Some((p.platform, 0)),
    };
    let mut out = vec![];
    for _ in 0..10 {
        let page = cat.list_files(&request).await?.value;
        for f in page
            .items
            .into_iter()
            .filter(|f| compatible(f, p, &request.target))
        {
            match version {
                Some("latest-compatible") if f.channel != Channel::Release => continue,
                Some(v)
                    if v != "latest-compatible"
                        && f.reference.id != v
                        && f.version.as_deref() != Some(v)
                        && f.filename != v =>
                {
                    continue;
                }
                _ => out.push(f),
            }
        }
        let Some(next) = page.cursor else { break };
        if !out.is_empty() {
            break;
        }
        ensure!(next.1 > request.cursor.unwrap().1, "版本列表分页异常");
        request.cursor = Some(next);
    }
    out.sort_by(|a, b| b.published.cmp(&a.published));
    Ok(out)
}

pub async fn upgrade(cat: &catalog::Catalog, old: &Mod, t: Target, version: &str) -> Result<Mod> {
    let p = project(&old.platform, &old.project_id)?;
    let mut matches = files(cat, &p, t, Some(version)).await?;
    ensure!(
        !matches.is_empty(),
        "{}无匹配的兼容版本 {version}",
        old.slug
    );
    ensure!(
        version == "latest-compatible" || matches.len() == 1,
        "有多个匹配文件，请指定文件ID"
    );
    let file = matches.remove(0);
    let algo = if p.platform == Platform::Modrinth {
        Algorithm::Sha1
    } else {
        Algorithm::Murmur2
    };
    let hash = file
        .digests
        .iter()
        .find(|d| d.algorithm == algo)
        .context("目标版本缺少平台校验值")?;
    let mut m = old.clone();
    m.file_id = file.reference.id;
    m.hash = hash.value.clone();
    m.download_urls = file.url.into_iter().collect();
    Ok(m)
}

pub async fn search(context: &Context, a: &Value) -> Result<Value> {
    let t = context.drafts.with(string_arg(a, "draft_id")?, |d| {
        Ok(target(
            crate::import::scanner::version_label(&d.summary.mc_version),
            &d.summary.loader,
        ))
    })?;
    let deps = install_deps(context).await?;
    if a.get("project_id").is_some() {
        let p = project(string_arg(a, "platform")?, string_arg(a, "project_id")?)?;
        let rows = files(&deps.catalog, &p, t, None).await?;
        return Ok(
            json!({"files":rows.iter().take(20).map(|f|json!({"id":f.reference.id,"filename":f.filename,"version":f.version,"channel":f.channel,"published":f.published,"digests":f.digests,"url":f.url})).collect::<Vec<_>>()}),
        );
    }
    let request = catalog::SearchRequest {
        query: string_arg(a, "query")?.to_owned(),
        target: t,
        sort: catalog::Sort::Relevance,
        page_size: 10,
        cursor: None,
    };
    let result = deps.catalog.search(&request).await?;
    Ok(
        json!({"projects":result.value.items.iter().flat_map(|m|m.sources.iter().map(|p|json!({
        "name":p.name,"slug":p.slug,"platform":if p.reference.platform==Platform::Modrinth{"mr"}else{"cf"},"project_id":p.reference.id
    }))).collect::<Vec<_>>(),"issues":result.issues}),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_targets_use_the_launchers_loader_spelling() {
        for (mc, loader, _) in crate::import::scanner::RUNTIMES {
            super::target(crate::import::scanner::version_label(mc), loader)
                .validate()
                .unwrap();
        }
    }
}

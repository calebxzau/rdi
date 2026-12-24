use super::files::{relative, write_atomic};
use super::*;
use crate::content_store::no_symlink_under;
use std::io::{Cursor, Write};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Asset {
    canvas_id: Uuid,
    revision: u64,
    resource: String,
    mcmeta: Option<Value>,
    #[serde(default)]
    export_atlas: bool,
}

fn resource_path(name: &str) -> Result<String> {
    let (namespace, path) = name
        .split_once(':')
        .context("Expected namespace:item/name without .png")?;
    relative(namespace)?;
    relative(path)?;
    ensure!(
        !namespace.contains('/')
            && !path.ends_with(".png")
            && [namespace, path].iter().all(|s| s
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_./-".contains(&c))),
        "Expected a lowercase resource location without extension"
    );
    Ok(format!("assets/{namespace}/textures/{path}.png"))
}

struct Output {
    files: BTreeMap<String, Vec<u8>>,
    warnings: Vec<String>,
}

fn encode(doc: &Document, name: &str, mcmeta: Option<&Value>, atlas: bool) -> Result<Output> {
    let state = doc.state();
    let mut warnings = Vec::new();
    if matches!(state.kind, AssetKind::Item | AssetKind::Block)
        && (!state.width.is_multiple_of(16) || !state.height.is_multiple_of(16))
    {
        warnings.push(format!("{name} has a side that is not a multiple of 16"));
    }
    let mut visible = false;
    let mut edge_delta = 0.0f64;
    for i in 0..state.frames.len() as u32 {
        let canvas = state.render(i, None, false)?;
        visible |= canvas.pixels().iter().any(|rgba| rgba[3] > 0);
        if state.kind == AssetKind::Block {
            let edges = inspect::edge_difference(&canvas);
            edge_delta = edge_delta
                .max(edges["left_right_mean_delta"].as_f64().unwrap())
                .max(edges["top_bottom_mean_delta"].as_f64().unwrap());
        }
    }
    ensure!(
        visible,
        "Cannot export an entirely transparent image ({name})"
    );
    if edge_delta > 0.0 {
        warnings.push(format!(
            "{name} opposite edges differ (max mean delta {edge_delta:.1}/255). Check tile_3x3"
        ));
    }
    let (png, meta) = pixel::export_animation(state, mcmeta)?;
    let mut files = BTreeMap::from([(name.to_owned(), png)]);
    if let Some(meta) = meta {
        files.insert(format!("{name}.mcmeta"), serde_json::to_vec_pretty(&meta)?);
    }
    if atlas {
        let index = json!({"width":state.width,"height":state.height,"regions":state.regions});
        files.insert(
            format!("{}.atlas.json", name.strip_suffix(".png").unwrap()),
            serde_json::to_vec_pretty(&index)?,
        );
    }
    Ok(Output { files, warnings })
}

impl Workspace<'_> {
    fn export_dir(&self) -> PathBuf {
        match &self.scope {
            Some((uid, project)) => self
                .root
                .join("projects/modpacks")
                .join(uid)
                .join(project.to_string())
                .join("exports"),
            None => self.exports.to_path_buf(),
        }
    }

    pub(super) fn export(
        &self,
        id: Uuid,
        revision: u64,
        mcmeta: Option<Value>,
        atlas: bool,
        path: Option<String>,
    ) -> Result<Value> {
        let p = self.at(id, revision)?;
        let dir = self.export_dir();
        let unique = Uuid::now_v7();
        let path = path.or_else(|| p.doc.export_path().map(str::to_owned));
        let named = path.is_some();
        let name = path.unwrap_or_else(|| format!("{id}-r{revision}-{unique}.png"));
        ensure!(
            relative(&name)?.ends_with(".png"),
            "Expected a relative PNG export_path"
        );
        let output = encode(&p.doc, &name, mcmeta.as_ref(), atlas)?;
        let mut info = identity(id, &p.doc);
        for warning in output.warnings {
            info.push_str(&format!("\nwarning={warning}"));
        }
        let path = if !named && output.files.len() == 1 {
            let path = dir.join(&name);
            write_atomic(self.root, &path, &output.files[&name], false)?;
            path
        } else {
            // Publish PNG, metadata and atlas together, always under a fresh directory.
            let temp = dir.join(format!(".{unique}.tmp"));
            let destination = dir.join(unique.to_string());
            no_symlink_under(self.root, &temp)?;
            fs::create_dir_all(&dir)?;
            fs::create_dir(&temp)?;
            let result = (|| -> Result<()> {
                for (file, bytes) in &output.files {
                    let path = temp.join(file);
                    fs::create_dir_all(path.parent().unwrap())?;
                    let mut out = File::create_new(&path)?;
                    out.write_all(bytes)?;
                    out.sync_all()?;
                }
                fs::rename(&temp, &destination)?;
                Ok(())
            })();
            if result.is_err()
                && let Err(error) = fs::remove_dir_all(&temp)
            {
                tracing::warn!(%error,"Could not clean up incomplete pixel export");
            }
            result?;
            for file in output.files.keys().filter(|s| *s != &name) {
                info.push_str(&format!("\nsidecar={}", destination.join(file).display()));
            }
            destination.join(name)
        };
        Ok(text(format!("{info}\npath={}", path.display())))
    }

    pub(super) fn export_pack(
        &self,
        assets: Vec<Asset>,
        pack_format: u32,
        description: Option<String>,
    ) -> Result<Value> {
        ensure!((1..=32).contains(&assets.len()), "Provide 1..=32 assets");
        ensure!(
            (1..=i32::MAX as u32).contains(&pack_format),
            "pack_format must be positive"
        );
        let description = description.unwrap_or_else(|| "RDI pixel art".into());
        ensure!(description.len() <= 1024, "Description too long");
        let meta = json!({"pack":{"pack_format":pack_format,"description":description}});
        let mut entries =
            BTreeMap::from([("pack.mcmeta".to_string(), serde_json::to_vec_pretty(&meta)?)]);
        let mut warnings = Vec::new();
        for (i, asset) in assets.iter().enumerate() {
            let name = resource_path(&asset.resource).with_context(|| format!("assets[{i}]"))?;
            let p = self.at(asset.canvas_id, asset.revision)?;
            let encoded = encode(&p.doc, &name, asset.mcmeta.as_ref(), asset.export_atlas)?;
            for (file, data) in encoded.files {
                ensure!(
                    entries.insert(file, data).is_none(),
                    "Duplicate resource {}",
                    asset.resource
                );
            }
            warnings.extend(encoded.warnings);
        }
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in &entries {
            zip.start_file(
                name,
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
            )?;
            zip.write_all(data)?;
        }
        let data = zip.finish()?.into_inner();
        let path = self
            .export_dir()
            .join(format!("resourcepack-{}.zip", Uuid::now_v7()));
        write_atomic(self.root, &path, &data, false)?;
        Ok(text(format!(
            "assets={} files={} warnings={}\npath={}",
            assets.len(),
            json!(entries.keys().collect::<Vec<_>>()),
            json!(warnings),
            path.display()
        )))
    }
}

//! Pixel documents live in this launcher. Each request resolves its account scope before
//! entering the worker. Holding the store for a batch keeps snapshots and revisions coherent.
mod export;
mod files;
mod inspect;
mod schema;

use anyhow::{Context, Result, anyhow, bail, ensure};
use export::Asset;
use files::Binding;
use inspect::Inspect;
use rdi_pixel_art::{
    self as pixel, AssetKind, Canvas, Document, LayerRole, Palette, Rect, Sources,
};
pub(super) use schema::{edit_schema, inspect_schema, project_schema};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

const MAX_CANVASES: usize = 32;
type Scope = Option<(String, Uuid)>;

pub(crate) struct Store {
    exports: PathBuf,
    projects: Mutex<BTreeMap<Uuid, Project>>,
    // Queue outside the blocking thread pool. References can be up to 4096x4096.
    slot: tokio::sync::Semaphore,
}

struct Workspace<'a> {
    root: &'a Path,
    exports: &'a Path,
    versions: &'a Path,
    scope: Scope,
    projects: &'a mut BTreeMap<Uuid, Project>,
}

struct Project {
    scope: Scope,
    project_id: Uuid,
    doc: Document,
    binding: Option<Binding>,
}

impl Default for Store {
    fn default() -> Self {
        Self::new(crate::paths::data_dir().join("pixel-art").join("exports"))
    }
}

impl Store {
    pub(super) fn new(exports: PathBuf) -> Self {
        Self {
            exports,
            projects: Mutex::default(),
            slot: tokio::sync::Semaphore::new(1),
        }
    }
}

impl Workspace<'_> {
    fn get(&self, id: Uuid) -> Result<&Project> {
        self.projects
            .get(&id)
            .filter(|p| p.scope == self.scope)
            .ok_or_else(|| unknown_canvas(id))
    }
    fn get_mut(&mut self, id: Uuid) -> Result<&mut Project> {
        self.projects
            .get_mut(&id)
            .filter(|p| p.scope == self.scope)
            .ok_or_else(|| unknown_canvas(id))
    }
    fn at(&self, id: Uuid, revision: u64) -> Result<&Project> {
        let p = self.get(id)?;
        ensure!(
            p.doc.revision() == revision,
            "Revision mismatch for {}. Received {revision}",
            identity(id, &p.doc)
        );
        Ok(p)
    }
    fn insert(
        &mut self,
        doc: Document,
        project_id: Uuid,
        binding: Option<Binding>,
    ) -> Result<Value> {
        ensure!(
            self.projects.len() < MAX_CANVASES,
            "Close a canvas before creating another (limit {MAX_CANVASES})"
        );
        let project = Project {
            scope: self.scope.clone(),
            project_id,
            doc,
            binding,
        };
        let id = Uuid::now_v7();
        let data = describe(id, &project);
        ensure!(
            !self.projects.contains_key(&id),
            "Canvas ID collision. Retry create"
        );
        self.check_budget(None, &project.doc)?;
        self.projects.insert(id, project);
        Ok(text(data))
    }
    fn check_budget(&self, exclude: Option<Uuid>, doc: &Document) -> Result<()> {
        let used: usize = self
            .projects
            .iter()
            .filter(|(id, _)| Some(**id) != exclude)
            .map(|(_, p)| p.doc.retained_bytes())
            .sum();
        ensure!(
            used + doc.retained_bytes() <= 256 << 20,
            "Pixel workspace memory limit (256 MiB). Save and close unused canvases"
        );
        Ok(())
    }
    fn update(
        &mut self,
        id: Uuid,
        revision: u64,
        change: impl FnOnce(&mut Document) -> Result<String>,
    ) -> Result<Value> {
        let mut next = self.at(id, revision)?.doc.clone();
        let message =
            change(&mut next).with_context(|| format!("canvas_id={id} revision={revision}"))?;
        self.check_budget(Some(id), &next)?;
        let result = text(format!("{} {message}", identity(id, &next)));
        self.get_mut(id)?.doc = next;
        Ok(result)
    }
    fn manage(&mut self, action: Manage) -> Result<Value> {
        match action {
            Manage::Create {
                width,
                height,
                quality,
                kind,
                source,
                export_path,
            } => {
                let (width, height) = canvas_size(kind, quality, width, height)?;
                let mut doc = Document::new(kind, width, height)?.with_export_path(export_path)?;
                if let Some(source) = source {
                    let canvas = self.snapshot(&source)?;
                    ensure!(
                        canvas.width() == width && canvas.height() == height,
                        "Initial image must match canvas dimensions"
                    );
                    let sources = Sources::from([(source.clone(), canvas)]);
                    doc.edit(
                        0,
                        None,
                        0,
                        &Palette::new(),
                        &[json!({"op":"blit","src_source":source,"dst_x":0,"dst_y":0})],
                        &sources,
                    )?;
                }
                self.insert(doc, Uuid::now_v7(), None)
            }
            Manage::Open { path } => {
                let (pid, doc, binding) = self.load(&path)?;
                self.insert(doc, pid, Some(binding))
            }
            Manage::Save {
                canvas_id,
                revision,
                path,
            } => self.save(canvas_id, revision, path),
            Manage::List { saved } => {
                if saved {
                    return Ok(text(serde_json::to_string(&self.saved()?)?));
                }
                let values: Vec<_> = self
                    .projects
                    .iter()
                    .filter(|(_, p)| p.scope == self.scope)
                    .map(|(&id, p)| describe(id, p))
                    .collect();
                Ok(text(if values.is_empty() {
                    "No active canvases.".to_owned()
                } else {
                    values.join("\n")
                }))
            }
            Manage::Close { canvas_id } => {
                let header = identity(canvas_id, &self.get(canvas_id)?.doc);
                self.projects.remove(&canvas_id);
                Ok(text(format!("{header} closed")))
            }
            Manage::Help { topic } => schema::help(topic.as_deref()).map(text),
            Manage::ImportLayer {
                canvas_id,
                revision,
                source,
                layer_name,
                role,
                frame,
                x,
                y,
            } => {
                let state = self.at(canvas_id, revision)?.doc.state();
                let canvas = self
                    .snapshot(&source)?
                    .placed(state.width, state.height, x, y)?;
                self.update(canvas_id, revision, |doc| {
                    doc.import_layer(
                        revision,
                        &layer_name,
                        role.unwrap_or(LayerRole::Reference),
                        frame,
                        &canvas,
                    )?;
                    Ok(format!("imported={layer_name}"))
                })
            }
            Manage::Undo {
                canvas_id,
                revision,
                steps,
            } => self.update(canvas_id, revision, |doc| {
                doc.undo(revision, steps.unwrap_or(1))?;
                Ok("undone".into())
            }),
            Manage::Redo {
                canvas_id,
                revision,
                steps,
            } => self.update(canvas_id, revision, |doc| {
                doc.redo(revision, steps.unwrap_or(1))?;
                Ok("redone".into())
            }),
            Manage::Export {
                canvas_id,
                revision,
                mcmeta,
                export_atlas,
                export_path,
            } => self.export(canvas_id, revision, mcmeta, export_atlas, export_path),
            Manage::ExportPack {
                assets,
                pack_format,
                description,
            } => self.export_pack(assets, pack_format, description),
        }
    }

    fn edit(&mut self, request: Edit) -> Result<Value> {
        let Edit {
            canvas_id: id,
            revision,
            layer,
            frame,
            mut palette,
            palette_source,
            ops,
        } = request;
        self.at(id, revision)?;
        ensure!((1..=128).contains(&ops.len()), "Expected 1..=128 ops");
        if let Some(source) = palette_source {
            let from = self
                .source_document(&source)?
                .context("palette_source requires a canvas or .rdipx file")?;
            for (name, &color) in &from.state().palette {
                palette
                    .entry(name.clone())
                    .or_insert_with(|| pixel::color_text(color));
            }
        }
        let mut sources = Sources::new();
        let mut pixels = 0;
        for (i, op) in ops.iter().enumerate() {
            if let Some(key) = op.get("src_source").and_then(Value::as_str)
                && !sources.contains_key(key)
            {
                ensure!(sources.len() < 16, "At most 16 source snapshots per batch");
                let canvas = self
                    .snapshot(key)
                    .with_context(|| format!("ops[{i}] source"))?;
                pixels += canvas.pixels().len();
                ensure!(
                    pixels <= 4096 * 4096,
                    "Source snapshots exceed 16 megapixels"
                );
                sources.insert(key.to_owned(), canvas);
            }
        }
        self.update(id, revision, |doc| {
            let changes = doc.edit(revision, layer.as_deref(), frame, &palette, &ops, &sources)?;
            Ok(format!(
                "changed_pixels={} changed_bbox={}",
                changes.changed_pixels,
                json!(changes.changed_bbox)
            ))
        })
    }
}

fn identity(id: Uuid, doc: &Document) -> String {
    format!("canvas_id={id} revision={}", doc.revision())
}
fn describe(id: Uuid, p: &Project) -> String {
    let s = p.doc.state();
    format!(
        "{} kind={} size={}x{} layers={} frames={} project_id={} path={}",
        identity(id, &p.doc),
        json!(s.kind).as_str().unwrap(),
        s.width,
        s.height,
        s.layers.len(),
        s.frames.len(),
        p.project_id,
        json!(p.binding.as_ref().map(|b| &b.name))
    )
}
fn unknown_canvas(id: Uuid) -> anyhow::Error {
    anyhow!("Unknown canvas_id={id}. Use pixel_project_manage with action=list.")
}
fn text(value: impl Into<String>) -> Value {
    json!({"text":value.into()})
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum TextureQuality {
    Low,
    Medium,
    #[default]
    High,
}

impl TextureQuality {
    fn side(self) -> u32 {
        match self {
            Self::Low => 16,
            Self::Medium => 32,
            Self::High => 64,
        }
    }
}

fn canvas_size(
    kind: AssetKind,
    quality: Option<TextureQuality>,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<(u32, u32)> {
    let texture = matches!(kind, AssetKind::Item | AssetKind::Block);
    ensure!(
        texture || quality.is_none(),
        "quality only applies to item and block"
    );
    match (width, height) {
        (None, None) if texture => {
            let side = quality.unwrap_or_default().side();
            Ok((side, side))
        }
        (Some(w), Some(h)) => {
            if let Some(quality) = quality {
                let side = quality.side();
                ensure!(
                    (w, h) == (side, side),
                    "Selected quality requires {side}x{side}. Omit quality to use {w}x{h}"
                );
            }
            Ok((w, h))
        }
        _ => bail!("Provide both width and height. For item or block you can omit both"),
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Manage {
    Create {
        width: Option<u32>,
        height: Option<u32>,
        quality: Option<TextureQuality>,
        kind: AssetKind,
        export_path: Option<String>,
        source: Option<String>,
    },
    Open {
        path: String,
    },
    Save {
        canvas_id: Uuid,
        revision: u64,
        path: Option<String>,
    },
    List {
        #[serde(default)]
        saved: bool,
    },
    Close {
        canvas_id: Uuid,
    },
    Help {
        topic: Option<String>,
    },
    ImportLayer {
        canvas_id: Uuid,
        revision: u64,
        source: String,
        layer_name: String,
        role: Option<LayerRole>,
        #[serde(default)]
        x: u32,
        #[serde(default)]
        y: u32,
        #[serde(default)]
        frame: u32,
    },
    Undo {
        canvas_id: Uuid,
        revision: u64,
        steps: Option<usize>,
    },
    Redo {
        canvas_id: Uuid,
        revision: u64,
        steps: Option<usize>,
    },
    Export {
        canvas_id: Uuid,
        revision: u64,
        mcmeta: Option<Value>,
        #[serde(default)]
        export_atlas: bool,
        export_path: Option<String>,
    },
    ExportPack {
        assets: Vec<Asset>,
        pack_format: u32,
        description: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    canvas_id: Uuid,
    revision: u64,
    layer: Option<String>,
    #[serde(default)]
    frame: u32,
    #[serde(default)]
    palette: Palette,
    palette_source: Option<String>,
    ops: Vec<Value>,
}
fn parse<T: DeserializeOwned>(args: &Value) -> Result<T> {
    let object = args.as_object().context("Arguments must be an object")?;
    if let Some((field, _)) = object.iter().find(|(_, value)| value.is_null()) {
        bail!("{field} cannot be null. Omit optional fields to use defaults.");
    }
    T::deserialize(args).context("Invalid pixel tool arguments")
}

pub(super) async fn run(
    context: &super::tools::Context,
    name: &str,
    args: &Value,
) -> Result<Value> {
    let store = context.pixel.clone();
    let _slot = store.slot.acquire().await?;
    let mut args = args.clone();
    let args_map = args.as_object_mut().context("Expected an object")?;
    let scope = if let Some(value) = args_map.remove("modpack_project_id") {
        let id = Uuid::deserialize(value).context("Expected modpack_project_id UUID")?;
        let uid = super::tools::signed_in(context).await?.api.uid()?;
        ensure!(
            !uid.is_empty()
                && uid.len() <= 128
                && uid
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
            "Invalid account ID"
        );
        Some((uid, id))
    } else {
        None
    };
    let versions = context.versions.clone();
    let name = name.to_owned();
    let store = store.clone();
    tokio::task::spawn_blocking(move || {
        let mut projects = store
            .projects
            .lock()
            .map_err(|_| anyhow!("Canvas store is unavailable"))?;
        let mut ws = Workspace {
            root: store.exports.parent().context("Missing pixel workspace")?,
            exports: &store.exports,
            versions: &versions,
            scope,
            projects: &mut projects,
        };
        match name.as_str() {
            "pixel_project_manage" => ws.manage(parse(&args)?),
            "pixel_canvas_edit" => ws.edit(parse(&args)?),
            "pixel_image_inspect" => ws.inspect(parse::<Inspect>(&args)?),
            _ => bail!("Unknown pixel tool: {name}"),
        }
    })
    .await
    .context("Pixel tool worker failed")?
}

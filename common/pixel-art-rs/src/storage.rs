use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use image::{ImageDecoder, Limits, codecs::png::PngDecoder};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::reference::archive_directory;
use crate::{AssetKind, Canvas, Document, Frame, Layer, Rect, Rgba8, State, encode_png};

const VERSION: u32 = 1;
const MANIFEST: &str = "manifest.json";
const PREVIEW: &str = "preview.png";
const MAX_PROJECT_BYTES: u64 = 64 << 20;
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
const MAX_PNG_BYTES: u64 = 2 << 20;
const MAX_CELS: usize = 32 * 256;
const MAX_DECODED_PIXELS: u64 = (32 + 1) * 262_144;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    id: Uuid,
    revision: u64,
    kind: AssetKind,
    width: u32,
    height: u32,
    palette: BTreeMap<String, Rgba8>,
    layers: Vec<Layer>,
    frames: Vec<Frame>,
    regions: BTreeMap<String, Rect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    export_path: Option<String>,
    next_layer_id: u32,
    cels: Vec<CelEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CelEntry {
    layer_id: u32,
    frame: u32,
    entry: String,
}

/// Store one project revision, including a preview of its first export frame.
pub fn encode_project(document: &Document, id: Uuid) -> Result<Vec<u8>> {
    let state = document.state();
    let cels = state
        .cels
        .keys()
        .enumerate()
        .map(|(index, &(layer_id, frame))| CelEntry {
            layer_id,
            frame,
            entry: format!("cels/{index}.png"),
        })
        .collect();
    let manifest = Manifest {
        version: VERSION,
        id,
        revision: document.revision(),
        kind: state.kind,
        width: state.width,
        height: state.height,
        palette: state.palette.clone(),
        layers: state.layers.clone(),
        frames: state.frames.clone(),
        regions: state.regions.clone(),
        export_path: document.export_path.clone(),
        next_layer_id: state.next_layer_id,
        cels,
    };

    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(MANIFEST, options)?;
    serde_json::to_writer(&mut zip, &manifest).context("Write the project manifest")?;
    zip.start_file(PREVIEW, options)?;
    zip.write_all(&encode_png(&state.render(0, None, false)?)?)?;
    for (cel, pixels) in manifest.cels.iter().zip(state.cels.values()) {
        let canvas = Canvas::from_pixels(state.width, state.height, pixels.as_ref().clone())?;
        zip.start_file(&cel.entry, options)?;
        zip.write_all(&encode_png(&canvas)?)?;
    }
    let bytes = zip.finish()?.into_inner();
    ensure!(
        bytes.len() as u64 <= MAX_PROJECT_BYTES,
        "Project exceeds 64 MiB"
    );
    Ok(bytes)
}

/// Restore a project revision with empty undo and redo history.
pub fn decode_project<R: Read + Seek>(mut reader: R) -> Result<(Uuid, Document)> {
    ensure!(
        reader.seek(SeekFrom::End(0))? <= MAX_PROJECT_BYTES,
        "Project exceeds 64 MiB"
    );
    let (directory_start, count) = archive_directory(&mut reader)?;
    ensure!(
        (1..=MAX_CELS as u64 + 2).contains(&count),
        "Project has an invalid number of ZIP entries"
    );
    let mut zip = ZipArchive::new(reader).context("Open the project ZIP")?;
    ensure!(
        zip.offset() == 0
            && zip.central_directory_start() == directory_start
            && zip.len() as u64 == count,
        "Project ZIP has a duplicate entry or inconsistent directory"
    );

    let mut total_bytes = 0;
    let mut ranges = Vec::with_capacity(zip.len());
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index)?;
        let name = entry.name();
        ensure!(
            entry.is_file() && !entry.encrypted() && entry.name_raw() == name.as_bytes(),
            "Project ZIP entries must be regular files with exact names"
        );
        let limit = if name == MANIFEST {
            MAX_MANIFEST_BYTES
        } else {
            ensure!(
                name == PREVIEW || cel_index(name).is_some(),
                "Unexpected project entry {name:?}"
            );
            MAX_PNG_BYTES
        };
        ensure!(
            (entry.compression() == CompressionMethod::Stored
                && entry.size() == entry.compressed_size())
                || (name == MANIFEST && entry.compression() == CompressionMethod::Deflated),
            "Unsupported compression for project entry {name:?}"
        );
        ensure!(
            entry.size() <= limit,
            "Project entry {name:?} exceeds its size limit"
        );
        total_bytes += entry.size();
        ensure!(
            total_bytes <= MAX_PROJECT_BYTES,
            "Project entry data exceeds 64 MiB"
        );
        let data = entry.data_start();
        ensure!(
            data <= directory_start && entry.compressed_size() <= directory_start - data,
            "Project entry {name:?} extends outside the ZIP data"
        );
        ranges.push((entry.header_start(), data + entry.compressed_size()));
    }
    ranges.sort_unstable();
    ensure!(
        ranges.windows(2).all(|pair| pair[0].1 <= pair[1].0),
        "Project ZIP entries overlap"
    );

    let manifest: Manifest = serde_json::from_slice(&read_entry(&mut zip, MANIFEST)?)
        .context("Read the project manifest")?;
    ensure!(
        manifest.version == VERSION,
        "Unsupported project version {}",
        manifest.version
    );
    let state = State {
        width: manifest.width,
        height: manifest.height,
        kind: manifest.kind,
        palette: manifest.palette,
        layers: manifest.layers,
        frames: manifest.frames,
        regions: manifest.regions,
        next_layer_id: manifest.next_layer_id,
        cels: BTreeMap::new(),
    };
    // Validate the frame size and all metadata before allocating any pixel buffers.
    let mut state = Document::restore(state, manifest.revision)?.state;
    let has_preview = zip.index_for_name(PREVIEW).is_some();
    ensure!(
        manifest.cels.len() <= MAX_CELS
            && zip.len() == 1 + usize::from(has_preview) + manifest.cels.len(),
        "Project ZIP entries do not match the manifest"
    );
    let image_count = manifest.cels.len() as u64 + u64::from(has_preview);
    ensure!(
        u64::from(state.width) * u64::from(state.height) * image_count <= MAX_DECODED_PIXELS,
        "Project exceeds its decoded pixel budget"
    );

    let mut cel_keys = BTreeSet::new();
    let mut cel_names = BTreeSet::new();
    for cel in &manifest.cels {
        ensure!(
            cel_index(&cel.entry).is_some() && zip.index_for_name(&cel.entry).is_some(),
            "Cel references an invalid or missing ZIP entry {:?}",
            cel.entry
        );
        ensure!(
            cel_names.insert(&cel.entry),
            "Repeated cel entry {:?}",
            cel.entry
        );
        ensure!(
            cel_keys.insert((cel.layer_id, cel.frame)),
            "Duplicate cel ({}, {})",
            cel.layer_id,
            cel.frame
        );
        ensure!(
            state.layers.iter().any(|layer| layer.id == cel.layer_id)
                && (cel.frame as usize) < state.frames.len(),
            "Cel ({}, {}) refers to an unknown layer or frame",
            cel.layer_id,
            cel.frame
        );
    }
    if has_preview {
        read_png(&mut zip, PREVIEW, state.width, state.height)?;
    }
    for cel in manifest.cels {
        let pixels = read_png(&mut zip, &cel.entry, state.width, state.height)?;
        state
            .cels
            .insert((cel.layer_id, cel.frame), Arc::new(pixels));
    }
    Ok((
        manifest.id,
        Document::restore(state, manifest.revision)?.with_export_path(manifest.export_path)?,
    ))
}

fn cel_index(name: &str) -> Option<usize> {
    let digits = name.strip_prefix("cels/")?.strip_suffix(".png")?;
    if digits.len() > 4
        || (digits.len() > 1 && digits.starts_with('0'))
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let index = digits.parse().ok()?;
    (index < MAX_CELS).then_some(index)
}

fn read_entry<R: Read + Seek>(zip: &mut ZipArchive<R>, name: &str) -> Result<Vec<u8>> {
    let entry = zip
        .by_name(name)
        .with_context(|| format!("Open project entry {name:?}"))?;
    let size = entry.size();
    let mut bytes = Vec::with_capacity(size as usize);
    entry
        .take(size + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Read project entry {name:?}"))?;
    ensure!(
        bytes.len() as u64 == size,
        "Project entry {name:?} has an inconsistent size"
    );
    Ok(bytes)
}

fn read_png<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    name: &str,
    width: u32,
    height: u32,
) -> Result<Vec<Rgba8>> {
    let bytes = read_entry(zip, name)?;
    // Check native IHDR instead of accepting formats the decoder converts to RGBA8.
    ensure!(
        bytes.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")
            && bytes.get(24..29) == Some(&[8, 6, 0, 0, 0])
            && bytes.ends_with(b"\x00\x00\x00\x00IEND\xae\x42\x60\x82"),
        "Project image {name:?} must be a complete, non-interlaced RGBA8 PNG"
    );
    let mut limits = Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(8 << 20);
    let decoder = PngDecoder::with_limits(Cursor::new(bytes), limits)
        .with_context(|| format!("Read project image {name:?}"))?;
    ensure!(
        decoder.dimensions() == (width, height),
        "Project image {name:?} has the wrong dimensions"
    );
    let mut pixels = vec![[0; 4]; (width * height) as usize];
    decoder
        .read_image(pixels.as_flattened_mut())
        .with_context(|| format!("Decode project image {name:?}"))?;
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BlendMode, LayerRole};
    use serde_json::{Value, json};

    fn project() -> (Uuid, Document) {
        let initial = Document::new(AssetKind::UiAtlas, 2, 1).unwrap();
        let mut state = initial.state().clone();
        let base = state.layers[0].id;
        state.frames.push(Frame { duration_ticks: 20 });
        let reference = state.next_layer_id;
        state.next_layer_id += 1;
        state.layers.insert(
            0,
            Layer {
                id: reference,
                name: "参考".into(),
                role: LayerRole::Reference,
                visible: true,
                locked: true,
                opacity: 111,
                blend: BlendMode::Multiply,
            },
        );
        state.palette.insert("accent".into(), [1, 200, 3, 98]);
        state.regions.insert("icon".into(), [1, 0, 1, 1]);
        state
            .cels
            .insert((base, 0), Arc::new(vec![[1, 200, 3, 98], [0; 4]]));
        state
            .cels
            .insert((base, 1), Arc::new(vec![[0; 4], [4, 5, 6, 250]]));
        state
            .cels
            .insert((reference, 0), Arc::new(vec![[255, 0, 0, 255]; 2]));
        let mut document = Document::restore(state, 83).unwrap();
        document.undo.push(initial.state().clone());
        (Uuid::now_v7(), document)
    }

    fn project_bytes() -> Vec<u8> {
        let (id, document) = project();
        encode_project(&document, id).unwrap()
    }

    fn entries(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
        let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let names: Vec<_> = zip.file_names().map(str::to_owned).collect();
        names
            .into_iter()
            .map(|name| {
                let bytes = read_entry(&mut zip, &name).unwrap();
                (name, bytes)
            })
            .collect()
    }

    fn archive(entries: BTreeMap<String, Vec<u8>>) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, bytes) in entries {
            zip.start_file(name, options).unwrap();
            zip.write_all(&bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn assert_rejected(bytes: Vec<u8>, reason: &str) {
        let error = decode_project(Cursor::new(bytes)).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }

    #[test]
    fn round_trip_retains_revision_and_sparse_cels_and_rebuilds_empty_history() {
        let (id, document) = project();
        let bytes = encode_project(&document, id).unwrap();
        let (restored_id, restored) = decode_project(Cursor::new(&bytes)).unwrap();
        assert_eq!(restored_id, id);
        assert_eq!(restored.state(), document.state());
        assert_eq!(restored.revision(), 83);
        assert_eq!(restored.history_depth(), (0, 0));
        assert_eq!(encode_project(&restored, id).unwrap(), bytes);

        let mut zip = ZipArchive::new(Cursor::new(&bytes)).unwrap();
        assert_eq!(
            read_png(&mut zip, PREVIEW, 2, 1).unwrap(),
            [[1, 200, 3, 98], [0; 4]]
        );

        let mut files = entries(&bytes);
        files.remove(PREVIEW);
        let (_, without_preview) = decode_project(Cursor::new(archive(files))).unwrap();
        assert_eq!(without_preview.state(), document.state());
    }

    #[test]
    fn rejects_unknown_paths_duplicates_and_unreferenced_entries() {
        let bytes = project_bytes();
        let files = entries(&bytes);
        let mut parent_path = files.clone();
        parent_path.insert("cels/../0.png".into(), vec![]);
        assert_rejected(archive(parent_path), "Unexpected project entry");

        let mut unreferenced = files.clone();
        unreferenced.insert("cels/7.png".into(), files[PREVIEW].clone());
        assert_rejected(archive(unreferenced), "entries do not match the manifest");

        let mut duplicate = files.clone();
        duplicate.insert("manifesX.json".into(), files[MANIFEST].clone());
        let mut duplicate = archive(duplicate);
        let mut position = 0;
        while let Some(offset) = duplicate[position..]
            .windows(13)
            .position(|name| name == b"manifesX.json")
        {
            position += offset;
            duplicate[position..position + 13].copy_from_slice(MANIFEST.as_bytes());
            position += 13;
        }
        assert_rejected(duplicate, "duplicate entry");
    }

    #[test]
    fn rejects_unknown_versions_malformed_cel_references_and_invalid_frame_size() {
        let files = entries(&project_bytes());
        let manifest: Value = serde_json::from_slice(&files[MANIFEST]).unwrap();

        for (reason, patch) in [
            ("Unsupported project version", json!({"version": 2})),
            ("Canvas width and height", json!({"height": 513})),
            (
                "Width × height × frames",
                json!({"width": 512, "height": 512}),
            ),
            ("unknown field", json!({"undo": []})),
        ] {
            let mut manifest = manifest.clone();
            manifest
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            let mut invalid = files.clone();
            invalid.insert(MANIFEST.into(), serde_json::to_vec(&manifest).unwrap());
            assert_rejected(archive(invalid), reason);
        }

        let first = &manifest["cels"][0];
        for (field, value, reason) in [
            ("entry", json!("cels/7.png"), "invalid or missing ZIP entry"),
            ("entry", first["entry"].clone(), "Repeated cel entry"),
            ("layer_id", json!(500), "unknown layer or frame"),
            ("frame", first["frame"].clone(), "Duplicate cel"),
        ] {
            let mut manifest = manifest.clone();
            manifest["cels"][1][field] = value;
            let mut invalid = files.clone();
            invalid.insert(MANIFEST.into(), serde_json::to_vec(&manifest).unwrap());
            assert_rejected(archive(invalid), reason);
        }
    }

    #[test]
    fn rejects_bad_images_oversized_manifest_corruption_and_truncation() {
        let bytes = project_bytes();
        let files = entries(&bytes);
        let mut wrong_size = files.clone();
        let small = Canvas::new(1, 1).unwrap();
        wrong_size.insert("cels/0.png".into(), encode_png(&small).unwrap());
        assert_rejected(archive(wrong_size), "wrong dimensions");

        let mut incomplete = files.clone();
        incomplete.get_mut(PREVIEW).unwrap().pop();
        assert_rejected(archive(incomplete), "complete, non-interlaced RGBA8 PNG");

        let mut oversized = files.clone();
        oversized.insert(MANIFEST.into(), vec![b' '; MAX_MANIFEST_BYTES as usize + 1]);
        assert_rejected(archive(oversized), "exceeds its size limit");

        let mut corrupt = bytes.clone();
        let mut zip = ZipArchive::new(Cursor::new(&bytes)).unwrap();
        let offset = zip.by_name(MANIFEST).unwrap().data_start() as usize;
        corrupt[offset] ^= 1;
        assert_rejected(corrupt, "Invalid checksum");
        assert_rejected(bytes[..bytes.len() - 3].to_vec(), "truncated");
    }
}

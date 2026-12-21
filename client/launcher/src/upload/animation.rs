//! Upload-only replacements. Keep names and numbering so resource lookups still resolve.
use super::reader::Context;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Seek, Write};

const MIN_FRAMES: usize = 30;
const MIN_BYTES: u64 = 2 * 1024 * 1024;
const MAX_HEADER: u64 = 64 * 1024;
const PNG: &[u8] = include_bytes!("../../assets/blank.png");
const JPEG: &[u8] = include_bytes!("../../assets/blank.jpg");
const WEBP: &[u8] = include_bytes!("../../assets/blank.webp");
const AVIF: &[u8] = include_bytes!("../../assets/blank.avif");

pub(super) type Replacements = BTreeMap<usize, &'static [u8]>;

fn numbered(name: &str) -> Option<(&str, u64, &'static str, &'static [u8])> {
    let (stem, extension) = name.rsplit_once('.')?;
    let prefix = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    let number = stem[prefix.len()..].parse().ok()?;
    let (extension, pixel) = match extension.to_ascii_lowercase().as_str() {
        "jpg" => ("jpg", JPEG),
        "jpeg" => ("jpeg", JPEG),
        "png" => ("png", PNG),
        "webp" => ("webp", WEBP),
        "avif" => ("avif", AVIF),
        _ => return None,
    };
    Some((prefix, number, extension, pixel))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Keep,
    Presentation,
    Gui,
    Unknown,
}

fn usage(path: &str) -> Use {
    let path = path.replace('\\', "/").to_ascii_lowercase();
    // A mod id or filename prefix like "video" does not identify a video directory.
    let path = match asset(&path) {
        Some((_, child)) if child.starts_with("textures/") => child,
        _ => path.as_str(),
    };
    let Some((directory, _)) = path.rsplit_once('/') else {
        return Use::Unknown;
    };
    let mut usage = Use::Unknown;
    for dir in directory.split('/') {
        match dir {
            "particle" | "particles" | "item" | "items" | "block" | "blocks" | "entity" | "entities" | "models" | "armor" | "effect"
            | "effects" | "mob_effect" | "mob_effects" | "hud" => return Use::Keep,
            "startup" | "loading" | "splash" | "video" | "videos" | "movie" | "intro" | "background" | "backgrounds" => {
                usage = Use::Presentation
            }
            "gui" if usage == Use::Unknown => usage = Use::Gui,
            _ => {}
        }
    }
    usage
}

fn widescreen(width: usize, height: usize) -> bool {
    let (w, h) = (width as u64, height as u64);
    w >= 800 && h >= 450 && (w * 9).abs_diff(h * 16) * 100 <= h * 16 * 2
}

/// Resolve paths below assets/<namespace>, including overrides and loose resource packs.
fn asset(path: &str) -> Option<(&str, &str)> {
    let rest = path
        .strip_prefix("assets/")
        .or_else(|| path.rsplit_once("/assets/").map(|(_, rest)| rest))?;
    rest.split_once('/')
}

#[derive(Default)]
struct References {
    sidecars: BTreeSet<String>,
    textures: BTreeSet<String>,
    directories: BTreeSet<String>,
}

impl References {
    fn texture(&mut self, id: &str) {
        if id.starts_with('#') {
            return;
        }
        let (ns, path) = id.split_once(':').unwrap_or(("minecraft", id));
        let path = path.strip_prefix("textures/").unwrap_or(path);
        self.textures.insert(format!("{ns}:{}", path.strip_suffix(".png").unwrap_or(path)));
    }

    fn collect(&mut self, kind: &str, json: &serde_json::Value) {
        if kind.starts_with("atlases/") {
            for source in json["sources"].as_array().into_iter().flatten() {
                if let Some(dir) = source["source"].as_str() {
                    self.directories.insert(dir.trim_end_matches('/').to_owned());
                }
                for key in ["resource", "palette_key"] {
                    if let Some(id) = source[key].as_str() {
                        self.texture(id);
                    }
                }
                for id in source["textures"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
                    self.texture(id);
                }
                for id in source["permutations"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                    .filter_map(|v| v.as_str())
                {
                    self.texture(id);
                }
            }
        } else {
            // Model texture slots and the ordered sprite list in particle definitions.
            let textures = &json["textures"];
            for id in textures
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
                .chain(textures.as_array().into_iter().flatten())
                .filter_map(|v| v.as_str())
            {
                self.texture(id);
            }
        }
    }

    fn protects(&self, name: &str) -> bool {
        if self.sidecars.contains(name) {
            return true;
        }
        let Some((ns, path)) = asset(name) else { return false };
        let Some(path) = path.strip_prefix("textures/") else { return false };
        let Some((stem, _)) = path.rsplit_once('.') else { return false };
        self.textures.contains(&format!("{ns}:{stem}")) || stem.match_indices('/').any(|(i, _)| self.directories.contains(&stem[..i]))
    }
}

/// Probe only the magic for ordinary files. Read image headers only for qualifying groups.
pub(super) fn scan<'a>(
    ctx: &Context,
    container: &str,
    files: impl Iterator<Item = (usize, &'a str, u64)>,
    mut read: impl FnMut(usize, u64, &mut Vec<u8>) -> Result<()>,
) -> Result<Replacements> {
    let parent = usage(container);
    let mut refs = References::default();
    let mut definitions = Vec::new();
    let mut groups = BTreeMap::new();
    let mut replacements = Replacements::new();
    let mut header = Vec::new();
    for (index, name, size) in files {
        ctx.cancel.check()?;
        if let Some(texture) = name.strip_suffix(".mcmeta") {
            refs.sidecars.insert(texture.to_owned());
        }
        header.clear();
        if size >= 4 {
            read(index, 4, &mut header)?;
        }
        if header == b"DMCV" {
            tracing::info!(name, size, "上传时清空启动视频");
            replacements.insert(index, &[]);
        } else if let Some((_, path)) = asset(name).filter(|(_, path)| path.ends_with(".json")) {
            if ["particles/", "models/item/", "models/block/", "atlases/"]
                .iter()
                .any(|dir| path.starts_with(dir))
            {
                definitions.push((index, path, size));
            }
        } else if let Some((prefix, number, ext, pixel)) = numbered(name) {
            let category = match (parent, usage(name)) {
                (Use::Keep, _) | (_, Use::Keep) => continue,
                (Use::Presentation, _) | (_, Use::Presentation) => Use::Presentation,
                (Use::Gui, _) | (_, Use::Gui) => Use::Gui,
                _ => continue,
            };
            groups
                .entry((prefix, ext))
                .or_insert_with(|| (category, pixel, Vec::new()))
                .2
                .push((number, index, size, name));
        }
    }
    for ((prefix, ext), (category, pixel, mut frames)) in groups {
        if frames.len() < MIN_FRAMES {
            continue;
        }
        let bytes = frames.iter().fold(0u64, |sum, f| sum.saturating_add(f.2));
        if bytes < MIN_BYTES {
            continue;
        }
        frames.sort_unstable_by_key(|f| f.0);
        let count = frames.len();
        let span = u128::from(frames[count - 1].0 - frames[0].0) + 1;
        if count as u128 * 100 < span * 95 || frames.windows(2).any(|w| w[0].0 == w[1].0) {
            continue;
        }
        // Only parse definitions if there is at least one plausible sequence.
        for (index, path, size) in definitions.drain(..) {
            ctx.cancel.check()?;
            const MAX_DEFINITION: u64 = 4 * 1024 * 1024;
            if size > MAX_DEFINITION {
                tracing::warn!(path, size, "资源定义过大，保留本层图片");
                return Ok(replacements);
            }
            header.clear();
            read(index, MAX_DEFINITION, &mut header)?;
            match serde_json::from_slice(&header) {
                Ok(json) => refs.collect(path, &json),
                Err(error) => {
                    tracing::warn!(path, %error, "无法解析资源定义，保留本层图片");
                    return Ok(replacements);
                }
            }
        }
        if frames.iter().any(|f| refs.protects(f.3)) {
            continue;
        }
        let mut dimensions = BTreeMap::new();
        for &(_, index, _, _) in &frames {
            ctx.cancel.check()?;
            header.clear();
            read(index, MAX_HEADER, &mut header)?;
            let Ok(size) = imagesize::blob_size(&header) else { break };
            if size.width == 0 || size.height == 0 || (category == Use::Gui && !widescreen(size.width, size.height)) {
                break;
            }
            *dimensions.entry((size.width, size.height)).or_insert(0usize) += 1;
        }
        // KillCam mixes 71 HD and 8 full-HD frames. Keep any group with unreadable headers.
        if dimensions.values().sum::<usize>() != count || dimensions.values().copied().max().unwrap_or(0) * 100 < count * 85 {
            continue;
        }
        let saved = bytes.saturating_sub(count as u64 * pixel.len() as u64);
        tracing::info!(prefix, ext, count, saved, "上传时替换动画序列帧");
        for (_, index, _, _) in frames {
            replacements.insert(index, pixel);
        }
    }
    Ok(replacements)
}

fn scan_zip<R: Read + Seek>(ctx: &Context, container: &str, zip: &mut zip::ZipArchive<R>) -> Result<Replacements> {
    let mut entries = Vec::new();
    for index in 0..zip.len() {
        let file = zip.by_index_raw(index)?;
        if !file.is_dir() {
            entries.push((index, file.name().replace('\\', "/"), file.size()));
        }
    }
    scan(
        ctx,
        container,
        entries.iter().map(|(i, n, s)| (*i, n.as_str(), *s)),
        |i, limit, buf| {
            zip.by_index(i)?.take(limit).read_to_end(buf)?;
            Ok(())
        },
    )
}

/// ZIP inside a mod, e.g. startup/frames.zip. Do not apply pack filters to private
/// containers or recompress unrelated entries. Leave opaque/unsupported ZIPs intact.
pub(super) fn embedded(ctx: &Context, bytes: Vec<u8>, name: &str) -> Result<Vec<u8>> {
    let Ok(mut zip) = zip::ZipArchive::new(Cursor::new(&bytes)) else {
        return Ok(bytes);
    };
    let changes = match scan_zip(ctx, name, &mut zip) {
        Ok(changes) => changes,
        Err(error) => {
            ctx.cancel.check()?;
            tracing::warn!(name, %error, "无法检查内嵌压缩包，保留原文件");
            return Ok(bytes);
        }
    };
    if changes.is_empty() {
        return Ok(bytes);
    }
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..zip.len() {
        ctx.cancel.check()?;
        let file = zip.by_index_raw(index)?;
        if let Some(pixel) = changes.get(&index) {
            out.start_file(file.name(), file.options())?;
            out.write_all(pixel)?;
        } else {
            out.raw_copy_file(file)?;
        }
    }
    Ok(out.finish()?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use crate::upload::reader_tests::with_ctx;

    #[test]
    fn sequence_thresholds_and_formats() {
        let dir = TestDir::new("rdi-animation");
        with_ctx(
            &dir,
            |_, _, _| panic!(),
            |ctx| {
                let check = |names: Vec<String>, size, image: &[u8], different: usize| {
                    scan(
                        ctx,
                        "",
                        names.iter().enumerate().map(|(i, n)| (i, n.as_str(), size)),
                        |i, limit, out| {
                            let bytes = if i < different {
                                include_bytes!("../../assets/sponsor.avif").as_slice()
                            } else {
                                image
                            };
                            out.extend_from_slice(&bytes[..bytes.len().min(limit as usize)]);
                            Ok(())
                        },
                    )
                    .unwrap()
                };
                let names = |n: usize| (0..n).map(|i| format!("intro/frame_{i}.png")).collect();
                for (ext, pixel) in [("png", PNG), ("WEBP", WEBP), ("avif", AVIF), ("JPEG", JPEG), ("jpg", JPEG)] {
                    let paths = (0..30).map(|i| format!("movie/{i:05}.{ext}")).collect();
                    let result = check(paths, 70_000, pixel, 0);
                    assert_eq!(result.len(), 30, "{ext}");
                    assert!(result.values().all(|v| *v == pixel));
                }
                assert_eq!(check(names(40), 70_000, PNG, 6).len(), 40);
                assert!(check(names(40), 70_000, PNG, 7).is_empty());
                assert!(check(names(29), 100_000, PNG, 0).is_empty());
                assert!(check(names(30), 69_000, PNG, 0).is_empty());
                assert!(check(names(30), 70_000, b"bad image", 0).is_empty());
                let mut gaps: Vec<String> = names(40);
                gaps.drain(10..12);
                assert_eq!(check(gaps.clone(), 70_000, PNG, 0).len(), 38);
                gaps.remove(10);
                assert!(check(gaps, 70_000, PNG, 0).is_empty());
                let tiles = (0..210).map(|i| format!("city_map/{}_{:02}.png", i / 15, i % 15)).collect();
                assert!(check(tiles, 100_000, PNG, 0).is_empty());
            },
        );
    }

    #[test]
    fn only_presentation_or_widescreen_gui_sequences_are_replaced() {
        assert!(usage("assets/video/textures/misc/intro01.png") == Use::Unknown);
        let dir = TestDir::new("rdi-animation-usage");
        with_ctx(
            &dir,
            |_, _, _| panic!(),
            |ctx| {
                let check = |container: &str, folder: &str, width: u32, height: u32| {
                    let mut png = PNG.to_vec();
                    png[16..20].copy_from_slice(&width.to_be_bytes());
                    png[20..24].copy_from_slice(&height.to_be_bytes());
                    let names: Vec<_> = (1..=44).map(|i| format!("{folder}/{i:02}.png")).collect();
                    scan(
                        ctx,
                        container,
                        names.iter().enumerate().map(|(i, n)| (i, n.as_str(), 70_000)),
                        |_, limit, out| {
                            out.extend_from_slice(&png[..png.len().min(limit as usize)]);
                            Ok(())
                        },
                    )
                    .unwrap()
                    .len()
                };
                for protected in [
                    "particle",
                    "item",
                    "entity",
                    "block",
                    "models",
                    "armor",
                    "effect",
                    "mob_effect",
                    "hud",
                ] {
                    assert_eq!(
                        check("", &format!("assets/test/textures/{protected}/background"), 1280, 720),
                        0,
                        "{protected}"
                    );
                }
                assert_eq!(check("assets/test/textures/particle/frames.zip", "startup", 1280, 720), 0);
                assert_eq!(check("assets/test/startup/frames.zip", "", 1280, 720), 44);
                assert_eq!(check("", "unknown", 1920, 1080), 0);
                assert_eq!(check("", "textures/gui", 853, 480), 44);
                assert_eq!(check("", "textures/gui", 1920, 1080), 44);
                assert_eq!(check("", "textures/gui", 640, 360), 0);
                assert_eq!(check("", "textures/gui/context_menu", 192, 540), 0);
                assert_eq!(check("", "textures/gui", 1024, 1024), 0);
                assert_eq!(check("", "textures/gui/background", 512, 512), 44);
            },
        );
    }

    #[test]
    fn one_reference_protects_the_whole_group_but_not_unrelated_frames_or_dmcv() {
        let dir = TestDir::new("rdi-animation-ref");
        with_ctx(
            &dir,
            |_, _, _| panic!(),
            |ctx| {
                let names: Vec<_> = ["demo", "other"]
                    .into_iter()
                    .flat_map(|ns| (1..=30).map(move |i| format!("overrides/assets/{ns}/textures/intro/f{i}.png")))
                    .collect();
                for (file, contents, expected) in [
                    ("models/item/item.json", r#"{"textures":{"layer0":"demo:intro/f2"}}"#, 30),
                    ("models/block/block.json", r#"{"textures":{"all":"demo:intro/f3"}}"#, 30),
                    ("particles/a.json", r#"{"textures":["demo:intro/f4"]}"#, 30),
                    (
                        "atlases/main.json",
                        r#"{"sources":[{"type":"single","resource":"demo:intro/f5"}]}"#,
                        30,
                    ),
                    (
                        "atlases/main.json",
                        r#"{"sources":[{"type":"directory","source":"intro","prefix":"items/"}]}"#,
                        0,
                    ),
                    ("textures/intro/f6.png.mcmeta", "{}", 30),
                    ("models/item/broken.json", "{broken", 0),
                ] {
                    let definition = format!("overrides/assets/demo/{file}");
                    let files = names.iter().enumerate().map(|(i, n)| (i, n.as_str(), 70_000)).chain([
                        (60, definition.as_str(), contents.len() as u64),
                        (61, "textures/item/unrelated.bin", 4),
                    ]);
                    let result = scan(ctx, "", files, |i, limit, out| {
                        let data = match i {
                            60 => contents.as_bytes(),
                            61 => b"DMCV",
                            _ => PNG,
                        };
                        out.extend_from_slice(&data[..data.len().min(limit as usize)]);
                        Ok(())
                    })
                    .unwrap();
                    assert!(result[&61].is_empty());
                    assert!(result.keys().all(|i| *i >= 30), "{file}");
                    assert_eq!(result.len(), expected + 1, "{file}");
                }
            },
        );
    }
}

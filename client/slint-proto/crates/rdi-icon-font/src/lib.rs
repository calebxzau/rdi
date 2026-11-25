//! The launcher's icon font, cut at build time to the glyphs the UI uses (`ICON-FONT-PLAN.md`).
//!
//! Icons are Symbols Nerd Font code points in the private use areas, written as `\u{...}` escapes
//! (or literal characters) in `ui/**/*.slint` and `src/**/*.rs`. In the release layout the
//! launcher's `build.rs` collects them, cuts the font with skera and gives Slint the result through
//! its include path; other builds embed the whole font.
use anyhow::{Context, Result, anyhow, bail, ensure};
use read_fonts::collections::IntSet;
use read_fonts::types::{GlyphId, NameId, Tag};
use read_fonts::{FontRef, TableProvider};
use skera::{DEFAULT_DROP_TABLES, DEFAULT_LAYOUT_FEATURES, Plan, SubsetFlags, subset_font};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where an icon code point appears, for error messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Use {
    pub file: PathBuf,
    pub line: usize,
}

/// Icon code points and where each one appears.
pub type Uses = BTreeMap<u32, Vec<Use>>;

/// English (United States), the name table language kept in the subset.
const NAME_LANGUAGE_EN_US: u16 = 0x409;

/// The BMP private use area and the supplementary private use planes 15 and 16.
pub fn is_private_use(code_point: u32) -> bool {
    (0xE000..=0xF8FF).contains(&code_point) || (0xF_0000..=0x10_FFFF).contains(&code_point)
}

/// Private-use code points in one file's text, with 1-based line numbers: `\u{HEX}` escapes, as
/// Rust and Slint write them, and literal characters.
pub fn scan_text(text: &str) -> Vec<(u32, usize)> {
    let mut found = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line_number = index + 1;
        let mut rest = line;
        while let Some(start) = rest.find("\\u{") {
            rest = &rest[start + 3..];
            let Some(end) = rest.find('}') else { break };
            // Rust allows `_` between the digits.
            let digits: String = rest[..end].chars().filter(|c| *c != '_').collect();
            if let Ok(code_point) = u32::from_str_radix(&digits, 16)
                && is_private_use(code_point)
            {
                found.push((code_point, line_number));
            }
        }
        found.extend(line.chars().map(u32::from).filter(|c| is_private_use(*c)).map(|c| (c, line_number)));
    }
    found
}

/// Icon code points in every `.slint` and `.rs` file under `roots`.
pub fn collect(roots: &[&Path]) -> Result<Uses> {
    let mut files = Vec::new();
    for root in roots {
        source_files(root, &mut files).with_context(|| format!("list the source files under {}", root.display()))?;
    }
    files.sort();
    let mut uses = Uses::new();
    for file in files {
        let text = std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
        for (code_point, line) in scan_text(&text) {
            uses.entry(code_point).or_default().push(Use { file: file.clone(), line });
        }
    }
    Ok(uses)
}

fn source_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            source_files(&path, files)?;
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("slint" | "rs")) {
            files.push(path);
        }
    }
    Ok(())
}

/// `font` cut to the code points in `uses`. Fails when a code point is not in the font, naming
/// where it is used, and checks that the result keeps the family name and every mapping.
pub fn subset(font: &[u8], uses: &Uses) -> Result<Vec<u8>> {
    ensure!(!uses.is_empty(), "no icon code points found; the scan roots are probably wrong");
    let source = FontRef::new(font).map_err(|e| anyhow!("read the icon font: {e}"))?;
    let cmap = source.cmap().map_err(|e| anyhow!("read the icon font's cmap: {e}"))?;
    let missing: Vec<String> = uses
        .iter()
        .filter(|(code_point, _)| cmap.map_codepoint(**code_point).is_none())
        .map(|(code_point, at)| format!("U+{code_point:04X} at {}", describe(at)))
        .collect();
    if !missing.is_empty() {
        bail!("the icon font has no glyph for: {}", missing.join("; "));
    }
    let family = family_name(&source)?;

    let unicodes: IntSet<u32> = uses.keys().copied().collect();
    let drop_tables: IntSet<Tag> = DEFAULT_DROP_TABLES.iter().copied().collect();
    let layout_features: IntSet<Tag> = DEFAULT_LAYOUT_FEATURES.iter().copied().collect();
    // hb-subset's defaults: name IDs 0-6 (copyright to PostScript name), English only.
    let name_ids: IntSet<NameId> = (0..=6).map(NameId::new).collect();
    let name_languages: IntSet<u16> = [NAME_LANGUAGE_EN_US].into_iter().collect();
    let plan = Plan::new(
        &IntSet::<GlyphId>::empty(),
        &unicodes,
        &source,
        SubsetFlags::default(),
        &drop_tables,
        &IntSet::all(),
        &layout_features,
        &name_ids,
        &name_languages,
    );
    let output = subset_font(&source, &plan).map_err(|e| anyhow!("subset the icon font: {e}"))?;

    let result = FontRef::new(&output).map_err(|e| anyhow!("read the subset icon font: {e}"))?;
    let result_family = family_name(&result)?;
    ensure!(result_family == family, "the subset font's family is {result_family:?}, not {family:?}");
    let result_cmap = result.cmap().map_err(|e| anyhow!("read the subset font's cmap: {e}"))?;
    for code_point in uses.keys() {
        ensure!(
            result_cmap.map_codepoint(*code_point).is_some_and(|glyph| glyph != GlyphId::NOTDEF),
            "the subset font lost U+{code_point:04X}"
        );
    }
    Ok(output)
}

/// The family name (name ID 1) Slint matches `font-family` against; Windows English first.
pub fn family_name(font: &FontRef) -> Result<String> {
    let name = font.name().map_err(|e| anyhow!("read the name table: {e}"))?;
    let records = name.name_record();
    let family = |record: &&read_fonts::tables::name::NameRecord| {
        record.name_id() == NameId::FAMILY_NAME && record.is_unicode()
    };
    let record = records
        .iter()
        .filter(family)
        .find(|record| record.platform_id() == 3 && record.language_id() == NAME_LANGUAGE_EN_US)
        .or_else(|| records.iter().find(family))
        .context("the font has no Unicode family name")?;
    let text = record.string(name.string_data()).map_err(|e| anyhow!("read the family name: {e}"))?;
    Ok(text.to_string())
}

fn describe(uses: &[Use]) -> String {
    uses.iter().map(|u| format!("{}:{}", u.file.display(), u.line)).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    const SOURCE_FONT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/symbolsnerdfont.ttf");

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("rdi-icon-font-{name}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn uses(code_points: &[u32]) -> Uses {
        code_points.iter().map(|c| (*c, vec![Use { file: PathBuf::from("ui/test.slint"), line: 1 }])).collect()
    }

    #[test]
    fn scan_finds_escapes_and_literals_with_line_numbers() {
        let text = "Text { text: \"\\u{f0c0}\"; }\n\
                    let pair = (\"\\u{F1B2}\", \"\\u{f0_e0}\");\n\
                    literal: \u{f449} and \u{f0001}\n";
        assert_eq!(
            scan_text(text),
            vec![(0xf0c0, 1), (0xf1b2, 2), (0xf0e0, 2), (0xf449, 3), (0xf0001, 3)]
        );
    }

    #[test]
    fn scan_skips_other_escapes() {
        // Byte order mark, NUL, an extension B ideograph, not hex, unterminated.
        let text = "\\u{feff} \\u{0} \\u{20000} \\u{zz} \\u{f0c0";
        assert_eq!(scan_text(text), Vec::new());
    }

    #[test]
    fn collect_reads_slint_and_rust_files_only() {
        let dir = TempDir::new("collect");
        std::fs::create_dir_all(dir.0.join("nested")).unwrap();
        std::fs::write(dir.0.join("a.slint"), "x\n\"\\u{f0c0}\"").unwrap();
        std::fs::write(dir.0.join("nested/b.rs"), "\"\\u{f0c0}\" \"\\u{f00d}\"").unwrap();
        std::fs::write(dir.0.join("notes.md"), "\\u{f015}").unwrap();

        let found = collect(&[dir.0.as_path()]).unwrap();

        assert_eq!(found.keys().copied().collect::<Vec<_>>(), vec![0xf00d, 0xf0c0]);
        assert_eq!(
            found[&0xf0c0],
            vec![Use { file: dir.0.join("a.slint"), line: 2 }, Use { file: dir.0.join("nested").join("b.rs"), line: 1 }]
        );
    }

    #[test]
    fn subset_keeps_family_and_requested_glyphs_only() {
        let font = std::fs::read(SOURCE_FONT).unwrap();
        let source = FontRef::new(&font).unwrap();
        assert!(source.cmap().unwrap().map_codepoint(0xf015u32).is_some());

        let output = subset(&font, &uses(&[0xf00d, 0xf0c0])).unwrap();

        assert!(output.len() < font.len() / 20, "subset is {} bytes", output.len());
        let result = FontRef::new(&output).unwrap();
        assert_eq!(family_name(&result).unwrap(), "Symbols Nerd Font");
        let cmap = result.cmap().unwrap();
        assert!(cmap.map_codepoint(0xf00du32).is_some());
        assert!(cmap.map_codepoint(0xf0c0u32).is_some());
        assert!(cmap.map_codepoint(0xf015u32).is_none());
    }

    #[test]
    fn subset_names_code_points_missing_from_the_font() {
        let font = std::fs::read(SOURCE_FONT).unwrap();
        let error = subset(&font, &uses(&[0xf0c0, 0x10fffd])).unwrap_err().to_string();
        assert!(error.contains("U+10FFFD at ui/test.slint:1"), "{error}");
        assert!(!error.contains("U+F0C0"), "{error}");
    }

    #[test]
    fn subset_refuses_an_empty_scan() {
        let font = std::fs::read(SOURCE_FONT).unwrap();
        assert!(subset(&font, &Uses::new()).is_err());
    }
}

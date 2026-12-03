//! J6: the files that describe a Slint launcher release (`J6-PLAN.md` sections 3 and 4).
//! `rdi-release` writes them, the launcher's updater reads them, and the master checks the same
//! rules in `LauncherReleaseStore.kt`.
//!
//! - `runtime/installed.json` ([`Installed`]): which file of an install holds which slot.
//! - `<platform>/<version>.json` ([`Manifest`]): every file of a release, with its patches.
//! - `blobs/<sha1>.zst`: a whole file. `patches/<from>-<to>.zst`: file `to` as zstd
//!   `--patch-from` against file `from`.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read, Write};

pub const PLATFORM_WINDOWS_X64: &str = "windows-x64";
pub const INSTALLED_SCHEMA: u32 = 1;
pub const INSTALLED_PATH: &str = "runtime/installed.json";
pub const MANIFEST_SCHEMA: u32 = 1;
pub const ZSTD_LEVEL: i32 = 19;
/// 2^27: the decoder limit of the zstd crate (installer) and of zstd-jni (the Compose launcher
/// reading `/update/updater`), so every blob decodes with their defaults.
pub const ZSTD_WINDOW_LOG: u32 = 27;
/// A patch is kept only if it is smaller than this share of the file's blob (decision D4).
pub const PATCH_KEEP_RATIO: f64 = 0.8;
/// Patches are made from this many earlier distinct contents of a slot (decision D4).
pub const PATCH_BASES: usize = 3;
/// Hex digits of a jar's sha1 that name its folder under `runtime/game-runtime/` (section 6).
pub const JAR_DIR_HEX: usize = 10;

/// `runtime/installed.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Installed {
    pub schema: u32,
    pub version: String,
    pub platform: String,
    pub files: Vec<InstalledFile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstalledFile {
    /// Relative to the install folder, with `/`.
    pub path: String,
    /// A stable name across versions, independent of versioned file names.
    pub slot: String,
    pub sha1: String,
    pub size: u64,
}

/// `<platform>/<version>.json` on the master, served by `/update2/<platform>/latest`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    pub version: String,
    pub platform: String,
    pub files: Vec<ManifestFile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestFile {
    pub path: String,
    pub slot: String,
    pub sha1: String,
    pub size: u64,
    /// Size of `blobs/<sha1>.zst`.
    pub zst_size: u64,
    /// Newest base first.
    pub patches: Vec<Patch>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    pub from: String,
    pub size: u64,
}

impl Installed {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.schema == INSTALLED_SCHEMA, "installed.json版本{}，只认{INSTALLED_SCHEMA}", self.schema);
        validate_files(self.files.iter().map(|f| (f.path.as_str(), f.slot.as_str(), f.sha1.as_str())))
    }
}

impl Manifest {
    /// The checks of `LauncherReleaseStore.validateManifest` on the master.
    pub fn validate(&self, platform: &str) -> Result<()> {
        ensure!(self.schema == MANIFEST_SCHEMA, "版本清单格式{}，只认{MANIFEST_SCHEMA}", self.schema);
        ensure!(self.platform == platform, "版本清单的平台是{}，不是{platform}", self.platform);
        compare_versions(&self.version, &self.version)?;
        validate_files(self.files.iter().map(|f| (f.path.as_str(), f.slot.as_str(), f.sha1.as_str())))?;
        for file in &self.files {
            ensure!(file.zst_size > 0, "{}的压缩大小为0", file.path);
            let mut froms = HashSet::new();
            for patch in &file.patches {
                ensure!(
                    is_sha1(&patch.from) && patch.from != file.sha1 && froms.insert(patch.from.as_str()) && patch.size > 0,
                    "{}的补丁无效: {}",
                    file.path,
                    patch.from
                );
            }
        }
        Ok(())
    }
}

fn validate_files<'a>(files: impl Iterator<Item = (&'a str, &'a str, &'a str)>) -> Result<()> {
    let mut paths = HashSet::new();
    let mut slots = HashSet::new();
    let mut launcher = false;
    for (path, slot, sha1) in files {
        ensure!(is_allowed_path(path), "不允许的文件路径: {path}");
        // Windows file names ignore case.
        ensure!(paths.insert(path.to_ascii_lowercase()), "文件路径重复: {path}");
        ensure!(is_slot(slot) && slots.insert(slot), "slot无效或重复: {slot}");
        ensure!(is_sha1(sha1), "{path}的sha1无效");
        launcher |= path == "start.exe";
    }
    ensure!(launcher, "缺少start.exe");
    Ok(())
}

/// Lower-case hex only, so one content never has two names.
pub fn is_sha1(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_slot(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.ends_with('-')
        && !value.contains("--")
        && value.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// Files outside `runtime/` that a release may write, next to the exe.
pub const INSTALL_FOLDER_FILES: [&str; 3] = ["start.exe", "dxcompiler.dll", "LICENSE-LLVM.txt"];
/// Entries of `runtime/` that belong to the updater, never to a release.
pub const UPDATER_OWNED: [&str; 4] = ["installed.json", "update-pending.json", "update-skip.json", ".staging"];

/// `start.exe`, `dxcompiler.dll`, `LICENSE-LLVM.txt`, or a file under `runtime/` that is not the
/// updater's own. No `..`, absolute paths, backslashes or names Windows cannot hold.
pub fn is_allowed_path(path: &str) -> bool {
    if INSTALL_FOLDER_FILES.contains(&path) {
        return true;
    }
    let Some(rest) = path.strip_prefix("runtime/") else { return false };
    let mut segments = rest.split('/').peekable();
    if segments.peek().is_some_and(|first| UPDATER_OWNED.contains(first)) {
        return false;
    }
    segments.all(is_safe_segment)
}

fn is_safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment.trim() == segment
        && !segment.ends_with('.')
        && !segment.chars().any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
}

/// Dotted numeric versions, `6.8.0` < `6.8.10`. Anything else is an error, so a typo never
/// sorts silently.
pub fn compare_versions(a: &str, b: &str) -> Result<Ordering> {
    fn parts(version: &str) -> Result<Vec<u64>> {
        ensure!(!version.is_empty(), "版本号为空");
        version
            .split('.')
            .map(|part| {
                ensure!(!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()), "版本号无效: {version}");
                part.parse::<u64>().with_context(|| format!("版本号无效: {version}"))
            })
            .collect()
    }
    let (a, b) = (parts(a)?, parts(b)?);
    let len = a.len().max(b.len());
    let at = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
    Ok((0..len).map(|i| at(&a, i).cmp(&at(&b, i))).find(|o| o.is_ne()).unwrap_or(Ordering::Equal))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha1_hex(bytes: &[u8]) -> String {
    hex(&Sha1::digest(bytes))
}

/// A writer that hashes and counts what passes through it.
pub struct HashingWriter<W> {
    pub inner: W,
    hasher: Sha1,
    pub written: u64,
}

impl<W: Write> HashingWriter<W> {
    pub fn new(inner: W) -> Self {
        Self { inner, hasher: Sha1::new(), written: 0 }
    }

    /// The sha1 of everything written.
    pub fn finish(self) -> (W, String, u64) {
        (self.inner, hex(&self.hasher.finalize()), self.written)
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Compresses a whole file into a blob.
pub fn encode_blob<W: Write>(mut input: impl Read, output: W) -> io::Result<W> {
    let mut encoder = zstd::stream::write::Encoder::new(output, ZSTD_LEVEL)?;
    encoder.include_checksum(true)?;
    encoder.long_distance_matching(true)?;
    encoder.window_log(ZSTD_WINDOW_LOG)?;
    io::copy(&mut input, &mut encoder)?;
    encoder.finish()
}

/// `zstd --patch-from=base target`: `target` with `base` as the reference prefix.
///
/// Measured on the 54MB launcher (2026-11-26): with level 19's own long-distance settings a
/// build that differs by 4KB gave a 3.3MB patch (the zstd CLI: 11.7KB); a minimum long-distance
/// match of 16 bytes gives 10.6KB. Between two real builds it changes little (3.14MB → 3.13MB)
/// and costs no time. Decoding is unaffected.
pub fn encode_patch<W: Write>(base: &[u8], target: &[u8], output: W) -> io::Result<W> {
    let mut encoder = zstd::stream::write::Encoder::with_ref_prefix(output, ZSTD_LEVEL, base)?;
    encoder.include_checksum(true)?;
    encoder.long_distance_matching(true)?;
    encoder.window_log(ZSTD_WINDOW_LOG)?;
    encoder.set_parameter(zstd::zstd_safe::CParameter::LdmMinMatch(16))?;
    encoder.set_pledged_src_size(Some(target.len() as u64))?;
    encoder.write_all(target)?;
    encoder.finish()
}

/// Decodes a blob into `output`; returns the bytes written.
pub fn decode_blob(input: impl Read, mut output: impl Write) -> io::Result<u64> {
    let mut decoder = zstd::stream::read::Decoder::new(input)?;
    decoder.window_log_max(ZSTD_WINDOW_LOG)?;
    io::copy(&mut decoder, &mut output)
}

/// Decodes a patch against `base` into `output`; returns the bytes written. A wrong base is not
/// always an error here, so callers check the sha1 of the result.
pub fn decode_patch(base: &[u8], patch: impl Read, mut output: impl Write) -> io::Result<u64> {
    decode_patch_buffered(base, BufReader::new(patch), &mut output)
}

fn decode_patch_buffered(base: &[u8], patch: impl BufRead, output: &mut impl Write) -> io::Result<u64> {
    let mut decoder = zstd::stream::read::Decoder::with_ref_prefix(patch, base)?;
    decoder.window_log_max(ZSTD_WINDOW_LOG)?;
    io::copy(&mut decoder, output)
}

/// `runtime/game-runtime/<first 10 hex of sha1>/<name>`: a changed jar gets a new folder and
/// keeps its file name, so a running game keeps its open jars and JPMS module names stay.
pub fn game_runtime_jar_path(sha1: &str, name: &str) -> Result<String> {
    ensure!(is_sha1(sha1), "sha1无效: {sha1}");
    if name.contains(['/', '\\']) || !name.ends_with(".jar") {
        bail!("jar文件名无效: {name}");
    }
    Ok(format!("{}/{name}", &sha1[..JAR_DIR_HEX]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(files: Vec<ManifestFile>) -> Manifest {
        Manifest { schema: 1, version: "6.8.0".into(), platform: PLATFORM_WINDOWS_X64.into(), files }
    }

    fn file(path: &str, slot: &str, sha1: &str) -> ManifestFile {
        ManifestFile { path: path.into(), slot: slot.into(), sha1: sha1.into(), size: 3, zst_size: 3, patches: vec![] }
    }

    #[test]
    fn paths_follow_the_master_rules() {
        for ok in ["start.exe", "dxcompiler.dll", "LICENSE-LLVM.txt", "runtime/mod_catalog.db", "runtime/game-runtime/0a1b2c3d4e/zstd-jni-1.5.7-23-win_amd64.jar"] {
            assert!(is_allowed_path(ok), "{ok}");
        }
        for bad in [
            "", "START.EXE", "config.toml", "lib/x.jar", "runtime", "runtime/", "runtime/../start.exe", "runtime/./x",
            "runtime//x", "runtime\\x", "/runtime/x", "C:/runtime/x", "runtime/a:b", "runtime/x.", "runtime/ x",
            "runtime/installed.json", "runtime/update-pending.json", "runtime/update-skip.json", "runtime/.staging/x",
        ] {
            assert!(!is_allowed_path(bad), "{bad}");
        }
    }

    #[test]
    fn manifest_validation() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let ok = manifest(vec![file("start.exe", "launcher", &a), file("runtime/x.jar", "x", &b)]);
        ok.validate(PLATFORM_WINDOWS_X64).unwrap();
        assert!(ok.validate("linux-x64").is_err());
        assert!(manifest(vec![file("runtime/x.jar", "x", &b)]).validate(PLATFORM_WINDOWS_X64).is_err());
        assert!(manifest(vec![file("start.exe", "launcher", &a), file("runtime/x.jar", "launcher", &b)]).validate(PLATFORM_WINDOWS_X64).is_err());
        assert!(manifest(vec![file("start.exe", "launcher", &a.to_uppercase())]).validate(PLATFORM_WINDOWS_X64).is_err());
        let mut patched = file("start.exe", "launcher", &a);
        patched.patches = vec![Patch { from: a.clone(), size: 1 }];
        assert!(manifest(vec![patched.clone()]).validate(PLATFORM_WINDOWS_X64).is_err());
        patched.patches = vec![Patch { from: b.clone(), size: 1 }, Patch { from: b.clone(), size: 2 }];
        assert!(manifest(vec![patched]).validate(PLATFORM_WINDOWS_X64).is_err());
        let mut bad_version = ok.clone();
        bad_version.version = "6.8.0-beta".into();
        assert!(bad_version.validate(PLATFORM_WINDOWS_X64).is_err());
    }

    #[test]
    fn manifest_json_uses_camel_case() {
        let json = serde_json::to_value(manifest(vec![file("start.exe", "launcher", &"a".repeat(40))])).unwrap();
        assert_eq!(json["files"][0]["zstSize"], 3);
        assert!(json["files"][0]["patches"].as_array().unwrap().is_empty());
    }

    #[test]
    fn versions_compare_numerically() {
        assert_eq!(compare_versions("6.8.0", "6.8.10").unwrap(), Ordering::Less);
        assert_eq!(compare_versions("6.10.0", "6.9.9").unwrap(), Ordering::Greater);
        assert_eq!(compare_versions("6.8", "6.8.0").unwrap(), Ordering::Equal);
        assert!(compare_versions("6.8.0", "6.8.x").is_err());
        assert!(compare_versions("6..8", "6.8").is_err());
    }

    #[test]
    fn blob_and_patch_round_trip() {
        // xorshift noise: zstd cannot shrink it, so only the base makes the patch small.
        let mut state = 0x9e37_79b9u32;
        let base: Vec<u8> = (0..1_200_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        let mut target = base.clone();
        target[1000..1010].copy_from_slice(b"0123456789");
        target.extend_from_slice(b"tail");

        let blob = encode_blob(target.as_slice(), Vec::new()).unwrap();
        let mut out = HashingWriter::new(Vec::new());
        decode_blob(blob.as_slice(), &mut out).unwrap();
        let (_, sha1, written) = out.finish();
        assert_eq!((sha1, written), (sha1_hex(&target), target.len() as u64));

        let patch = encode_patch(&base, &target, Vec::new()).unwrap();
        assert!(patch.len() * 10 < blob.len(), "patch {} blob {}", patch.len(), blob.len());
        let mut out = Vec::new();
        decode_patch(&base, patch.as_slice(), &mut out).unwrap();
        assert_eq!(out, target);

        // A wrong base is caught by the result's sha1, if not by the decoder.
        let mut wrong_base = base.clone();
        wrong_base[50_000] ^= 0xff; // a byte the patch copies from the base
        let mut out = Vec::new();
        let decoded = decode_patch(&wrong_base, patch.as_slice(), &mut out);
        assert!(decoded.is_err() || sha1_hex(&out) != sha1_hex(&target));
    }

    #[test]
    fn jar_paths_get_a_sha1_folder() {
        let sha1 = "0a1b2c3d4e5f60718293a4b5c6d7e8f901234567";
        assert_eq!(game_runtime_jar_path(sha1, "kotlin-stdlib-2.4.21.jar").unwrap(), "0a1b2c3d4e/kotlin-stdlib-2.4.21.jar");
        assert!(game_runtime_jar_path(sha1, "../x.jar").is_err());
        assert!(game_runtime_jar_path(sha1, "x.zip").is_err());
        assert!(game_runtime_jar_path("xyz", "x.jar").is_err());
    }
}

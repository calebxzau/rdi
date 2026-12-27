//! `rdi-release pack ...`: builds `client.tar.zst` for Windows, Linux or macOS (J6a/N3b).
//! `rdi-release prepare`: verifies a package and stages only new files outside the local mirror.
//! `rdi-release publish ...`: turns that package into update files in a local mirror of the
//! master's `client-libs/launcher/` (J6b/N3b); with `--updater` (Windows only), also updates
//! `client-libs/updaters/` for Compose migration.
//! `rdi-release verify ...` / `extract ...`: verifies and unpacks a standard `client.tar.zst`.
mod core;
mod installer;
mod pack;
mod publish;
mod runtime;

use anyhow::{Context, Result, bail, ensure};
use rdi_update_format::Platform;
use std::path::PathBuf;

const USAGE: &str = "rdi-release pack [--platform <windows-x64|linux-x64|macos-arm64>] --cargo-toml <launcher Cargo.toml> --launcher <bin> \
[--dxcompiler <dll> --dxc-license <txt>] --license <txt> --game-runtime <dir> \
--out <client.tar.zst>
       rdi-release runtime [--platform <id>] [--media-dir <dir>] [--cache <dir>] [--out <dir>]
       rdi-release prepare --package <client.tar.zst> [--installer <exe>] --platform <id> --version <version> --mirror <dir> --out <dir>
       rdi-release prepare-batch --mirror <dir> --version <version> --root <dir> <platform> ...
       rdi-release publish --prepared <dir> --platform <id> --version <version> --mirror <dir> [--updater <dir>]
       rdi-release publish --package <client.tar.zst> --mirror <client-libs/launcher> \
[--updater <client-libs/updaters>]
       rdi-release deploy --package <client.tar.zst> [--installer <exe>] --server <dir> --mirror <dir> --prepared <dir> --platform <id> --version <version> [--updater <dir>] (--dry-run | --confirm)
       rdi-release rollback --server <dir> --mirror <dir> --platform <id> --version <version> [--updater <dir>] (--dry-run | --confirm)
       rdi-release cleanup --server <dir> (--dry-run | --confirm)
       rdi-release verify --package <client.tar.zst> [--platform <id>] [--installer <exe>]
       rdi-release extract --package <client.tar.zst> --out <dir> [--platform <id>]";

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some(cmd @ ("core-pack" | "core-zst" | "core-status" | "core-rollback")) => core::run(cmd, args.collect()),
        // SSH receiver. The installer stays on the Windows publisher and is checked there.
        #[cfg(target_os = "linux")]
        Some("receive") => run_server("receive", args),
        Some(command @ ("deploy" | "rollback" | "cleanup")) => run_server(command, args),
        Some("runtime") => run_runtime(args),
        Some("pack") => run_pack(args),
        Some("prepare") => run_prepare(args),
        Some("prepare-batch") => run_prepare_batch(args),
        Some("publish") => run_publish(args),
        Some("verify") => run_verify(args),
        Some("extract") => run_extract(args),
        _ => bail!("用法: {USAGE}"),
    }
}

fn run_server(command: &str, args: impl Iterator<Item = String>) -> Result<()> {
    let mut args: Vec<_> = args.collect();
    let flags: Vec<_> = args.iter().filter(|s| matches!(s.as_str(), "--confirm" | "--dry-run")).collect();
    ensure!(flags.len() == 1, "请指定--dry-run预演，获得发布授权后使用--confirm，二者只能选一个");
    let dry = flags[0] == "--dry-run";
    args.retain(|s| !matches!(s.as_str(), "--confirm" | "--dry-run"));
    let mut options = Options::parse(args.into_iter())?;
    let server = options.take("--server")?;
    if command == "cleanup" {
        options.finish()?;
        return publish::server::cleanup(&server, dry);
    }
    let prepared = if command != "rollback" { Some(options.take("--prepared")?) } else { None };
    let (platform, version) = options.identity()?;
    let installed = if prepared.is_some() {
        let package = options.take("--package")?;
        let installed = pack::verify_complete(&package).context("标准包校验失败")?;
        if platform.is_windows() && command == "deploy" {
            installer::verify(&options.take("--installer")?, &package)?;
        }
        Some(installed)
    } else {
        None
    };
    let request = publish::server::Request {
        installed,
        server,
        platform,
        version,
        prepared,
        mirror: options.take("--mirror")?,
        updater: options.take_optional("--updater"),
    };
    options.finish()?;
    request.run(dry)
}

fn run_runtime(args: impl Iterator<Item = String>) -> Result<()> {
    let mut options = Options::parse(args)?;
    let platform = match options.take_optional_str("--platform") {
        Some(id) => Platform::parse(&id)?,
        None => Platform::current().context("请指定--platform")?,
    };
    let media = options.take_optional("--media-dir").unwrap_or_else(|| "../../common/media-rs/build".into());
    let cache = options.take_optional("--cache").unwrap_or_else(|| "target/zstd-cache".into());
    let out = options.take_optional("--out").unwrap_or_else(|| "target/game-runtime".into());
    options.finish()?;
    runtime::export(platform, &media, &cache, &out)
}

fn run_pack(args: impl Iterator<Item = String>) -> Result<()> {
    let mut options = Options::parse(args)?;
    let platform = match options.take_optional_str("--platform") {
        Some(raw) => Platform::parse(&raw)?,
        None => Platform::WindowsX64,
    };
    let version = pack::launcher_version(&options.take("--cargo-toml")?)?;
    let inputs = pack::Inputs {
        platform,
        version,
        launcher: options.take("--launcher")?,
        dxcompiler: options.take_optional("--dxcompiler"),
        dxc_license: options.take_optional("--dxc-license"),
        license: options.take("--license")?,
        game_runtime: options.take("--game-runtime")?,
    };
    let out = options.take("--out")?;
    options.finish()?;
    let items = pack::plan(&inputs)?;
    let started = std::time::Instant::now();
    pack::write_package(&items, platform, &inputs.version, &out)?;
    let installed = pack::verify_complete(&out).context("安装包校验失败")?;
    let mut total = 0;
    for file in &installed.files {
        total += file.size;
        println!("{:>12}  {}  {:<24} {}", file.size, &file.sha1[..12], file.slot, file.path);
    }
    let packed = std::fs::metadata(&out)?.len();
    println!(
        "{} version {}: {} files, {} bytes -> {} bytes ({:.1}s) {}",
        installed.platform,
        installed.version,
        installed.files.len(),
        total,
        packed,
        started.elapsed().as_secs_f64(),
        out.display()
    );
    Ok(())
}

fn run_prepare(args: impl Iterator<Item = String>) -> Result<()> {
    let mut options = Options::parse(args)?;
    let package = options.take("--package")?;
    let mirror = options.take("--mirror")?;
    let out = options.take("--out")?;
    let (platform, version) = options.identity()?;
    if let Some(path) = options.take_optional("--installer") {
        ensure!(platform.is_windows(), "--installer仅适用于Windows");
        installer::verify(&path, &package)?;
    }
    options.finish()?;
    let installed = pack::verify_complete(&package).context("安装包校验失败")?;
    publish::prepare(&package, &installed, &mirror, &out, platform, &version)?;
    Ok(())
}

fn run_prepare_batch(args: impl Iterator<Item = String>) -> Result<()> {
    let mut args = args.peekable();
    let mut pairs = Vec::new();
    while args.peek().is_some_and(|arg| arg.starts_with("--")) {
        pairs.extend(args.by_ref().take(2));
    }
    let mut options = Options::parse(pairs.into_iter())?;
    let mirror = options.take("--mirror")?;
    let version = options.take_optional_str("--version").context("缺少--version")?;
    let root = options.take("--root")?;
    options.finish()?;
    let platforms = args.map(|id| Platform::parse(&id)).collect::<Result<Vec<_>>>()?;
    publish::prepare_batch(&mirror, &version, &root, &platforms)
}

fn run_publish(args: impl Iterator<Item = String>) -> Result<()> {
    let mut options = Options::parse(args)?;
    let mirror = options.take("--mirror")?;
    let updater = options.take_optional("--updater");
    let started = std::time::Instant::now();
    let check_updater = |platform: Platform| -> Result<()> {
        ensure!(updater.is_none() || platform.is_windows(), "--updater只支持Windows平台，不能用于{platform}");
        Ok(())
    };
    let report = if let Some(out) = options.take_optional("--prepared") {
        let (platform, version) = options.identity()?;
        options.finish()?;
        check_updater(platform)?;
        publish::publish_prepared(&out, &mirror, platform, &version)?
    } else {
        let package = options.take("--package")?;
        options.finish()?;
        let installed = pack::verify_complete(&package).context("安装包校验失败")?;
        check_updater(Platform::parse(&installed.platform)?)?;
        publish::publish_package(&package, &installed, &mirror, publish::KEEP_VERSIONS)?
    };
    let manifest = &report.manifest;
    let mut full = 0;
    for file in &manifest.files {
        full += file.zst_size;
        let new = if report.new_blobs.contains(&file.path) { "new" } else { "   " };
        println!("{:>12} {new} {}  {:<24} {}", file.zst_size, &file.sha1[..12], file.slot, file.path);
    }
    for note in &report.patches {
        let outcome = match &note.outcome {
            publish::PatchOutcome::Made(size) => format!("{size} bytes"),
            publish::PatchOutcome::Reused(size) => format!("{size} bytes (已有)"),
            publish::PatchOutcome::TooLarge { patch, blob } => {
                format!("不保留: {patch} bytes，是完整文件的{:.0}%", *patch as f64 * 100.0 / *blob as f64)
            }
            publish::PatchOutcome::BaseMissing => "不保留: 旧文件已归档".to_owned(),
        };
        println!("  patch {} from {}: {outcome}", note.path, &note.from[..12]);
    }
    for path in &report.archived {
        println!("  归档 {}", path.display());
    }
    println!(
        "{} {} published: {} files, {} bytes whole ({:.1}s) -> {}",
        manifest.platform,
        manifest.version,
        manifest.files.len(),
        full,
        started.elapsed().as_secs_f64(),
        std::path::absolute(&mirror)?.display()
    );
    if let Some(dir) = updater {
        let written = publish::write_updater(&mirror, manifest, &dir)?;
        if let Some(path) = &written.archived {
            println!("  原来的启动程序已复制到 {}", path.display());
        }
        println!(
            "/update/updater -> start.exe {} ({}): Compose玩家下次打开Compose时会换成这个启动器",
            &written.sha1[..12],
            std::path::absolute(&dir)?.display()
        );
    }
    Ok(())
}

fn run_verify(args: impl Iterator<Item = String>) -> Result<()> {
    let mut options = Options::parse(args)?;
    let package = options.take("--package")?;
    let expected = options.take_optional_str("--platform").map(|raw| Platform::parse(&raw)).transpose()?;
    if let Some(path) = options.take_optional("--installer") {
        ensure!(expected == Some(Platform::WindowsX64), "安装器校验必须指定windows-x64");
        installer::verify(&path, &package)?;
    }
    options.finish()?;
    let installed = pack::verify_complete(&package).context("安装包校验失败")?;
    if let Some(expected) = expected {
        ensure!(installed.platform == expected.id(), "安装包平台是{}，不是{}", installed.platform, expected.id());
    }
    println!(
        "{} version {} ok: {} files ({})",
        installed.platform,
        installed.version,
        installed.files.len(),
        package.display()
    );
    Ok(())
}

fn run_extract(args: impl Iterator<Item = String>) -> Result<()> {
    let mut options = Options::parse(args)?;
    let package = options.take("--package")?;
    let out = options.take("--out")?;
    let expected = options.take_optional_str("--platform").map(|raw| Platform::parse(&raw)).transpose()?;
    options.finish()?;
    let installed = pack::verify_complete(&package).context("安装包校验失败")?;
    if let Some(expected) = expected {
        ensure!(installed.platform == expected.id(), "安装包平台是{}，不是{}", installed.platform, expected.id());
    }
    pack::extract(&package, &out)?;
    println!(
        "{} version {} extracted: {} files -> {}",
        installed.platform,
        installed.version,
        installed.files.len(),
        out.display()
    );
    Ok(())
}

/// `--name value` pairs, each given once.
struct Options(Vec<(String, String)>);

impl Options {
    fn parse(args: impl Iterator<Item = String>) -> Result<Self> {
        let mut pairs = Vec::new();
        let mut args = args.peekable();
        while let Some(name) = args.next() {
            if !name.starts_with("--") {
                bail!("多余的参数: {name}\n用法: {USAGE}");
            }
            let value = args.next().with_context(|| format!("{name}缺少值"))?;
            if pairs.iter().any(|(n, _)| *n == name) {
                bail!("{name}给了两次");
            }
            pairs.push((name, value));
        }
        Ok(Self(pairs))
    }

    fn take(&mut self, name: &str) -> Result<PathBuf> {
        let index = self.0.iter().position(|(n, _)| n == name).with_context(|| format!("缺少{name}\n用法: {USAGE}"))?;
        Ok(PathBuf::from(self.0.remove(index).1))
    }

    fn take_optional(&mut self, name: &str) -> Option<PathBuf> {
        self.take_optional_str(name).map(PathBuf::from)
    }

    fn take_optional_str(&mut self, name: &str) -> Option<String> {
        let index = self.0.iter().position(|(n, _)| n == name)?;
        Some(self.0.remove(index).1)
    }

    fn identity(&mut self) -> Result<(Platform, String)> {
        let platform = self.take_optional_str("--platform").context("缺少--platform")?;
        let version = self.take_optional_str("--version").context("缺少--version")?;
        Ok((Platform::parse(&platform)?, version))
    }

    fn finish(self) -> Result<()> {
        if let Some((name, _)) = self.0.first() {
            bail!("未知参数: {name}\n用法: {USAGE}");
        }
        Ok(())
    }
}

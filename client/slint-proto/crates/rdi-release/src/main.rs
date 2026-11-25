//! `rdi-release pack ...`: builds `client.tar.zst` for `client/installer` (J6a).
//! `tools/release-pack.ps1` builds the inputs and calls this; see `J6-PLAN.md`.
mod pack;

use anyhow::{Context, Result, bail};
use std::path::PathBuf;

const USAGE: &str = "rdi-release pack --app-versions <libs.versions.toml> --launcher <exe> \
--dxcompiler <dll> --dxc-license <txt> --license <txt> --game-runtime <dir> --mod-catalog <db> \
--out <client.tar.zst>";

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("pack") => run_pack(args),
        _ => bail!("用法: {USAGE}"),
    }
}

fn run_pack(args: impl Iterator<Item = String>) -> Result<()> {
    let mut options = Options::parse(args)?;
    let version = pack::app_version(&options.take("--app-versions")?)?;
    let inputs = pack::Inputs {
        version,
        launcher: options.take("--launcher")?,
        dxcompiler: options.take("--dxcompiler")?,
        dxc_license: options.take("--dxc-license")?,
        license: options.take("--license")?,
        game_runtime: options.take("--game-runtime")?,
        mod_catalog: options.take("--mod-catalog")?,
    };
    let out = options.take("--out")?;
    options.finish()?;
    let items = pack::plan(&inputs)?;
    let started = std::time::Instant::now();
    pack::write_package(&items, &inputs.version, &out)?;
    let installed = pack::verify(&out).context("安装包校验失败")?;
    let mut total = 0;
    for file in &installed.files {
        total += file.size;
        println!("{:>12}  {}  {:<24} {}", file.size, &file.sha1[..12], file.slot, file.path);
    }
    let packed = std::fs::metadata(&out)?.len();
    println!(
        "version {}: {} files, {} bytes -> {} bytes ({:.1}s) {}",
        installed.version,
        installed.files.len(),
        total,
        packed,
        started.elapsed().as_secs_f64(),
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

    fn finish(self) -> Result<()> {
        if let Some((name, _)) = self.0.first() {
            bail!("未知参数: {name}\n用法: {USAGE}");
        }
        Ok(())
    }
}

use anyhow::{Context, Result, bail};
pub struct Config {
    pub gallery: bool,
    pub ui_proof: bool,
    pub ui_proof_script: bool,
    /// Keep the scene moving on the proof screen. It normally holds its last frame, like any non-menu screen.
    pub ui_proof_live_scene: bool,
    /// Measure scripted wheel scrolling on the real menu screen.
    pub menu_proof: bool,
    pub solid: bool,
    /// Slint renderer name: `femtovg-wgpu`, or `software` in 兼容模式显示 (`render_mode`), which
    /// sets it at start unless `--renderer` was given.
    pub renderer: String,
    /// `--renderer` was given: it decides alone, without the automatic fallback.
    pub renderer_explicit: bool,
    /// Skip the glass underlay, to measure the renderer with real content but nothing of ours.
    pub no_scene: bool,
    pub gpu_setup: crate::gpu_setup::Mode,
    pub scene: rdi_launcher::scene::diagnostics::Options,
    pub scale: Option<f32>,
    pub log: String,
    pub server: String,
    /// J6a: arguments of the old `start.exe` (`client/updater`), accepted and ignored so old
    /// shortcuts and scripts keep working; logged once logging is up.
    pub ignored: Vec<String>,
}
/// The RDI server address: `RDI_PROTO_SERVER` for development, else the production one.
pub fn primary_server() -> String {
    std::env::var("RDI_PROTO_SERVER").unwrap_or_else(|_| "https://rdi.calebxzhou.cn:65331".into())
}

impl Config {
    pub fn read() -> Result<Self> {
        Self::parse(std::env::args().skip(1))
    }

    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self> {
        let mut c = Self {
            gallery: false,
            ui_proof: false,
            ui_proof_script: false,
            ui_proof_live_scene: false,
            menu_proof: false,
            solid: false,
            renderer: crate::render_mode::GPU.into(),
            renderer_explicit: false,
            no_scene: false,
            gpu_setup: crate::gpu_setup::Mode::Manual,
            scene: Default::default(),
            scale: None,
            log: "info".into(),
            server: primary_server(),
            ignored: Vec::new(),
        };
        let mut args = args.into_iter();
        while let Some(a) = args.next() {
            if is_old_updater_argument(&a) {
                c.ignored.push(a);
                continue;
            }
            match a.as_str() {
                "--gallery" => c.gallery = true,
                "--ui-proof" => c.ui_proof = true,
                "--ui-proof-script" => { c.ui_proof = true; c.ui_proof_script = true; }
                "--ui-proof-live-scene" => { c.ui_proof = true; c.ui_proof_live_scene = true; }
                "--menu-proof" => c.menu_proof = true,
                // Older benchmark scripts still pass these flags.
                "--show-others" | "--all-playable" => {}
                "--solid-window" => c.solid = true,
                // The glass pass is gone (2026-11-28); older measurement scripts mean "no scene".
                "--no-glass" => c.no_scene = true,
                "--no-scene" => c.no_scene = true,
                "--background" => {
                    let name = args.next().context("--background需要背景名称")?;
                    anyhow::ensure!(name == "parade", "启动器仅支持parade背景：{name}");
                }
                "--renderer" => {
                    c.renderer = args.next().context("--renderer需要渲染器名称")?;
                    c.renderer_explicit = true;
                }
                "--scale" => {
                    let s: f32 = args.next().context("--scale需要数值")?.parse()?;
                    anyhow::ensure!(
                        s.is_finite() && (0.5..=4.0).contains(&s),
                        "缩放需在0.5到4之间"
                    );
                    c.scale = Some(s);
                }
                "--log" => c.log = args.next().context("--log需要日志级别")?,
                _ => {
                    if let Some(mode) = a.strip_prefix("--gpu-setup=") {
                        c.gpu_setup = crate::gpu_setup::Mode::parse(mode)?;
                    } else if !c.scene.parse(&a)? {
                        bail!("未知参数：{a}")
                    }
                }
            }
        }
        Ok(c)
    }
    /// Dev builds only: `RDI_PROTO_USR` and `RDI_PROTO_PWD` sign in at once, so agents and
    /// scripts can test without a password on disk. The release layout never reads them.
    #[cfg(not(feature = "release-layout"))]
    pub fn dev_credentials() -> Option<(String, String)> {
        Some((std::env::var("RDI_PROTO_USR").ok()?, std::env::var("RDI_PROTO_PWD").ok()?))
    }
    #[cfg(feature = "release-layout")]
    pub fn dev_credentials() -> Option<(String, String)> {
        None
    }
}

/// `client/updater` `parse_launch_options`: `--debug`, `--app-logs`, `--no-update` and
/// `--jvmArg=...`, compared without case as there.
fn is_old_updater_argument(argument: &str) -> bool {
    const JVM_ARGUMENT_PREFIX: &str = "--jvmarg=";
    ["--debug", "--app-logs", "--no-update"].iter().any(|old| argument.eq_ignore_ascii_case(old))
        || argument.get(..JVM_ARGUMENT_PREFIX.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(JVM_ARGUMENT_PREFIX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Config> {
        Config::parse(args.iter().map(|a| a.to_string()))
    }

    #[test]
    fn old_start_exe_arguments_are_ignored() {
        let c = parse(&["--debug", "--APP-LOGS", "--no-update", "--jvmArg=-Xmx4G -Dx=1", "--log", "debug"]).unwrap();
        assert_eq!(c.ignored, ["--debug", "--APP-LOGS", "--no-update", "--jvmArg=-Xmx4G -Dx=1"]);
        assert_eq!(c.log, "debug");
    }

    #[test]
    fn unknown_arguments_still_fail() {
        assert!(parse(&["--updat"]).is_err());
        assert!(parse(&["--jvm"]).is_err());
        assert!(parse(&[]).unwrap().ignored.is_empty());
    }
}

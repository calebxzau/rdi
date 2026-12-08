//! Creates the DX12 device before Slint starts, so Slint does not probe it again and the shader
//! compiler can fall back from DXC to FXC on GPUs that DXC cannot serve.
use anyhow::{Result, bail};
use slint::wgpu_30::{WGPUConfiguration, WGPUSettings, wgpu};
use std::path::PathBuf;

const DXC_DLL: &str = "dxcompiler.dll";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Manual,
    /// Let Slint create the device, as a control for startup measurements.
    Automatic,
}

impl Mode {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "manual" => Ok(Self::Manual),
            "automatic" => Ok(Self::Automatic),
            _ => bail!("--gpu-setup只能是manual或automatic：{value}"),
        }
    }
}

/// DX12 on Windows: the lightest GPU path measured on the AMD iGPU (Vulkan and GL cost more).
/// `WGPU_BACKEND` still overrides it for comparisons, and leaves device creation to Slint.
/// An error means no usable GPU (no DX12 device, or only the software adapter): the caller starts
/// Slint's software renderer instead (兼容模式显示, `render_mode`).
pub fn configuration(mode: Mode) -> Result<WGPUConfiguration> {
    let mut settings = WGPUSettings::default();
    settings.device_memory_hints = memory_hints();
    if cfg!(windows) {
        // HWND swapchains are opaque; DirectComposition preserves the rounded window's alpha.
        settings.backend_options.dx12.presentation_system =
            wgpu::Dx12SwapchainKind::from_env().unwrap_or(wgpu::Dx12SwapchainKind::DxgiFromVisual);
    }
    if !cfg!(windows) || std::env::var_os("WGPU_BACKEND").is_some() {
        return Ok(WGPUConfiguration::Automatic(settings));
    }
    settings.backends = wgpu::Backends::DX12;
    if mode == Mode::Automatic {
        return Ok(WGPUConfiguration::Automatic(settings));
    }
    // Slint's own switch for a software adapter, so comparisons with WARP keep working.
    let input = manual_input(&settings, std::env::var_os("SLINT_WGPU_CPU").is_some());
    let context = rdi_renderer::gpu::create(&input, bundled_dxc().as_deref())?;
    // Slint's global platform keeps its copy until thread-local destructors after Windows
    // ends the other threads. Device destruction then hangs 5s and crashes (0xC0000409).
    // Keep one reference alive and let the OS reclaim it at process exit.
    std::mem::forget((
        context.instance.clone(),
        context.adapter.clone(),
        context.device.clone(),
        context.queue.clone(),
    ));
    Ok(WGPUConfiguration::Manual {
        instance: context.instance,
        adapter: context.adapter,
        device: context.device,
        queue: context.queue,
    })
}

/// Suballocation blocks of 4-8MiB, so every texture over 8MiB (all window-sized targets) gets a
/// heap of its own that is freed with it. Slint's default lets blocks grow to 64MiB; textures
/// recreated at a new window size then leave partly used blocks behind, and on 2026-11-28 ten
/// maximize/restore cycles grew the reserved memory from 180 to 308MiB while use stayed at 122MiB.
fn memory_hints() -> wgpu::MemoryHints {
    const MIB: u64 = 1024 * 1024;
    wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: 4 * MIB..8 * MIB }
}

fn manual_input(settings: &WGPUSettings, allow_software_adapter: bool) -> rdi_renderer::gpu::GpuSettings {
    rdi_renderer::gpu::GpuSettings {
        backends: settings.backends,
        instance_flags: settings.instance_flags,
        backend_options: settings.backend_options.clone(),
        instance_memory_budget_thresholds: settings.instance_memory_budget_thresholds,
        power_preference: settings.power_preference,
        device_label: settings.device_label.as_deref().map(str::to_owned),
        device_required_features: settings.device_required_features,
        device_required_limits: settings.device_required_limits.clone(),
        device_experimental_features: settings.device_experimental_features,
        device_memory_hints: settings.device_memory_hints.clone(),
        allow_software_adapter,
    }
}

/// J6c `--self-check`: the device a start would create, without a window. A staged launcher runs
/// this before it replaces the running one; a GPU or driver crash then keeps the old launcher.
/// A launcher in 兼容模式显示 passes `software`: its starts create no device, and a driver that
/// crashes would otherwise reject every update.
pub fn self_check(software: bool) -> Result<()> {
    if !cfg!(windows) || software {
        return Ok(());
    }
    let mut settings = WGPUSettings::default();
    settings.device_memory_hints = memory_hints();
    settings.backends = wgpu::Backends::DX12;
    // A software adapter passes: such a machine starts in software and only needs the exe to run.
    let context = rdi_renderer::gpu::create(&manual_input(&settings, true), bundled_dxc().as_deref())?;
    // Same reason as in `configuration`: never destroy the device.
    std::mem::forget(context);
    Ok(())
}

/// Only our own copy is used, so a `dxcompiler.dll` elsewhere on the search path is never picked up.
fn bundled_dxc() -> Option<PathBuf> {
    let path = std::env::current_exe().ok()?.parent()?.join(DXC_DLL);
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mode_parsing() {
        assert_eq!(Mode::parse("manual").unwrap(), Mode::Manual);
        assert_eq!(Mode::parse("automatic").unwrap(), Mode::Automatic);
        assert!(Mode::parse("other").is_err());
    }
}

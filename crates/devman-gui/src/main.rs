#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod worker;

use devman_core::{Diagnostics, Env, SdkBridge, SystemRunner};
use std::path::PathBuf;
use std::sync::Arc;

fn log_dir(env_home: Option<PathBuf>) -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from))
        .or_else(|| env_home.map(|h| h.join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("devman").join("logs")
}

/// Pick the best adapter, accepting software ones (WARP / llvmpipe) so the UI
/// still starts in VMs and Windows Sandbox. Lists adapters on stderr.
fn select_adapter(
    adapters: &[eframe::egui_wgpu::wgpu::Adapter],
    surface: Option<&eframe::egui_wgpu::wgpu::Surface<'_>>,
) -> Result<eframe::egui_wgpu::wgpu::Adapter, String> {
    use eframe::egui_wgpu::wgpu::DeviceType;
    for a in adapters {
        let i = a.get_info();
        eprintln!("wgpu adapter: {} ({:?}, {:?})", i.name, i.device_type, i.backend);
    }
    adapters
        .iter()
        .filter(|a| surface.is_none_or(|s| a.is_surface_supported(s)))
        .max_by_key(|a| match a.get_info().device_type {
            DeviceType::DiscreteGpu => 5,
            DeviceType::IntegratedGpu => 4,
            DeviceType::VirtualGpu => 3,
            DeviceType::Cpu => 2,
            DeviceType::Other => 1,
        })
        .cloned()
        .ok_or_else(|| format!("対応する GPU/ソフトウェアアダプターがありません（{} 件検出）", adapters.len()))
}

fn main() -> eframe::Result {
    let mut sdk_arg: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--sdk" {
            sdk_arg = args.next().map(PathBuf::from);
        } else if let Some(v) = a.strip_prefix("--sdk=") {
            sdk_arg = Some(PathBuf::from(v));
        }
    }
    let env = Env::from_process();
    let diag = Diagnostics::detect(sdk_arg.as_deref(), &env);
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let runner = Arc::new(SystemRunner::default());
    // Use a JDK installed by devman in the user data dir, if any.
    runner.set_java_home(env.bundled_jdk_dir().and_then(|d| devman_core::installer::local_java_home(&d)));
    let bridge = Arc::new(SdkBridge::new(diag, log_dir(home), runner.clone()));

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([960.0, 600.0]).with_title("devman"),
        // Windows Sandbox / VMs often lack OpenGL 2.0 but have DirectX (WARP),
        // so use wgpu (DX12 with GL fallback) on Windows.
        wgpu_options: {
            let mut o = eframe::egui_wgpu::WgpuConfiguration::default();
            if let eframe::egui_wgpu::WgpuSetup::CreateNew(c) = &mut o.wgpu_setup {
                c.native_adapter_selector = Some(std::sync::Arc::new(select_adapter));
            }
            o
        },
        renderer: if cfg!(windows) { eframe::Renderer::Wgpu } else { eframe::Renderer::Glow },
        ..Default::default()
    };
    eframe::run_native("devman", options, Box::new(move |_cc| Ok(Box::new(app::App::new(bridge, runner, env)))))
}

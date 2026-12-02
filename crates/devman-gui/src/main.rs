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
        renderer: if cfg!(windows) { eframe::Renderer::Wgpu } else { eframe::Renderer::Glow },
        ..Default::default()
    };
    eframe::run_native("devman", options, Box::new(move |_cc| Ok(Box::new(app::App::new(bridge, runner, env)))))
}

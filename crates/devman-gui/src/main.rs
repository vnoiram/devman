#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod fonts;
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RendererChoice {
    /// Try OpenGL first; if the window cannot be created, restart with wgpu.
    Auto,
    Glow,
    Wgpu,
}

impl RendererChoice {
    fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "glow" | "gl" | "opengl" => Some(Self::Glow),
            "wgpu" | "dx12" => Some(Self::Wgpu),
            _ => None,
        }
    }
}

struct Args {
    sdk: Option<PathBuf>,
    renderer: RendererChoice,
}

/// `--sdk <path>`, `--renderer auto|glow|wgpu` (or env `DEVMAN_RENDERER`).
fn parse_args() -> Args {
    let mut sdk = None;
    let mut renderer = std::env::var("DEVMAN_RENDERER").ok().and_then(|v| RendererChoice::parse(&v)).unwrap_or(RendererChoice::Auto);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--sdk" {
            sdk = args.next().map(PathBuf::from);
        } else if let Some(v) = a.strip_prefix("--sdk=") {
            sdk = Some(PathBuf::from(v));
        } else if a == "--renderer" || a.starts_with("--renderer=") {
            let v = a.strip_prefix("--renderer=").map(str::to_string).or_else(|| args.next());
            match v.as_deref().and_then(RendererChoice::parse) {
                Some(r) => renderer = r,
                None => eprintln!("unknown renderer {v:?} (use auto|glow|wgpu)"),
            }
        }
    }
    Args { sdk, renderer }
}

fn run(args: &Args, renderer: eframe::Renderer) -> eframe::Result {
    let zoom = std::env::var("DEVMAN_ZOOM").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(1.0).clamp(0.5, 3.0);
    let env = Env::from_process();
    let diag = Diagnostics::detect(args.sdk.as_deref(), &env);
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let runner = Arc::new(SystemRunner::default());
    // Use a JDK installed by devman in the user data dir, if any.
    runner.set_java_home(env.bundled_jdk_dir().and_then(|d| devman_core::installer::local_java_home(&d)));
    let bridge = Arc::new(SdkBridge::new(diag, log_dir(home), runner.clone()));

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([960.0, 600.0]).with_title("devman"),
        wgpu_options: {
            let mut o = eframe::egui_wgpu::WgpuConfiguration::default();
            if let eframe::egui_wgpu::WgpuSetup::CreateNew(c) = &mut o.wgpu_setup {
                c.native_adapter_selector = Some(std::sync::Arc::new(select_adapter));
            }
            o
        },
        renderer,
        ..Default::default()
    };
    eframe::run_native("devman", options, Box::new(move |cc| {
            if fonts::install_cjk_font(&cc.egui_ctx).is_none() {
                eprintln!("no system CJK font found; Japanese text may not render");
            }
            // Zoom stays at 1.0 by default: fractional scaling makes text blurry, so larger
            // text is done via font sizes instead. Ctrl +/- (or DEVMAN_ZOOM) still works.
            cc.egui_ctx.set_zoom_factor(zoom);
            cc.egui_ctx.style_mut(|s| {
                // Roomier layout: easier to click and read.
                s.spacing.item_spacing = eframe::egui::vec2(10.0, 9.0);
                s.spacing.button_padding = eframe::egui::vec2(14.0, 7.0);
                s.spacing.interact_size.y = 30.0;
                s.spacing.window_margin = eframe::egui::Margin::same(16);
                s.spacing.menu_margin = eframe::egui::Margin::same(10);
                s.spacing.indent = 22.0;
                use eframe::egui::{FontId, TextStyle};
                for (style, size) in [
                    (TextStyle::Small, 12.0),
                    (TextStyle::Body, 15.0),
                    (TextStyle::Button, 15.0),
                    (TextStyle::Monospace, 14.0),
                    (TextStyle::Heading, 21.0),
                ] {
                    let family = s.text_styles[&style].family.clone();
                    s.text_styles.insert(style, FontId::new(size, family));
                }
            });
            Ok(Box::new(app::App::new(bridge, runner, env)))
        }),)
}

fn main() -> eframe::Result {
    let args = parse_args();
    match args.renderer {
        RendererChoice::Glow => run(&args, eframe::Renderer::Glow),
        RendererChoice::Wgpu => run(&args, eframe::Renderer::Wgpu),
        RendererChoice::Auto => {
            let err = match run(&args, eframe::Renderer::Glow) {
                Ok(()) => return Ok(()),
                Err(e) => e,
            };
            // winit allows only one event loop per process, so retry in a fresh process.
            eprintln!("OpenGL renderer failed ({err}); retrying with wgpu");
            let mut cmd = std::process::Command::new(std::env::current_exe().map_err(|e| eframe::Error::AppCreation(Box::new(e)))?);
            if let Some(sdk) = &args.sdk {
                cmd.arg("--sdk").arg(sdk);
            }
            cmd.args(["--renderer", "wgpu"]);
            match cmd.status() {
                Ok(st) if st.success() => Ok(()),
                Ok(st) => {
                    eprintln!("wgpu renderer exited with {st}");
                    std::process::exit(st.code().unwrap_or(1));
                }
                Err(e) => Err(eframe::Error::AppCreation(Box::new(e))),
            }
        }
    }
}

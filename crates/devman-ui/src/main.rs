#![cfg_attr(windows, windows_subsystem = "windows")]

mod ext;
mod filepick;
mod state;
mod worker;

slint::include_modules!();

use devman_core::settings::Settings;
use devman_core::{Diagnostics, Env, SdkBridge, SystemRunner};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::Duration;

fn log_dir(home: Option<PathBuf>) -> PathBuf {
    // Lets a debug launcher (e.g. the sandbox kit) collect logs in a shared folder.
    if let Some(d) = std::env::var_os("DEVMAN_LOG_DIR") {
        return PathBuf::from(d);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from))
        .or_else(|| home.map(|h| h.join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("devman").join("logs")
}

fn parse_sdk_arg() -> Option<PathBuf> {
    let mut sdk = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--sdk" {
            sdk = args.next().map(PathBuf::from);
        } else if let Some(v) = a.strip_prefix("--sdk=") {
            sdk = Some(PathBuf::from(v));
        }
    }
    sdk
}

fn main() -> Result<(), slint::PlatformError> {
    let env = Env::from_process();
    let diag = Diagnostics::detect(parse_sdk_arg().as_deref(), &env);
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let runner = Arc::new(SystemRunner::default());
    // Use a JDK installed by devman in the user data dir, if any.
    runner.set_java_home(
        env.bundled_jdk_dir()
            .and_then(|d| devman_core::installer::local_java_home(&d)),
    );
    let logs = log_dir(home);
    let log_file = logs.join("devman.log");
    // A debug launcher that sets DEVMAN_LOG_DIR wants the log regardless of settings.
    let log_forced = std::env::var_os("DEVMAN_LOG_DIR").is_some();
    let settings_path = env
        .bundled_sdk_dir()
        .and_then(|p| p.parent())
        .map(|d| d.join(Settings::FILE_NAME));
    let settings = settings_path
        .as_deref()
        .map(Settings::load)
        .unwrap_or_default();
    let bridge = Arc::new(SdkBridge::new(diag, logs, runner.clone()));

    let ui = MainWindow::new()?;
    let (tx, rx) = channel();
    let st = Rc::new(RefCell::new(state::State::new(bridge, runner, env, tx)));
    // Tool log (every SDK tool invocation) only when turned on in the settings.
    let log_on = settings.log_enabled || log_forced;
    st.borrow_mut()
        .configure(settings, settings_path, log_file.clone(), log_forced);
    if log_on {
        eprintln!("log: {}", log_file.display());
    }
    // Bluetooth bridges left by a devman that did not exit cleanly.
    if let Some(d) = st.borrow().data_dir() {
        devman_core::btbridge::cleanup_stale(d);
    }
    let bt = st.borrow().bt_manager();
    state::wire(&ui, &st);
    state::sync_diagnostics(&ui, &st.borrow());
    state::request_host_checks(&st);
    eprintln!("{}", ui.get_diag_text());

    // Worker events are applied on the UI thread.
    let poll = slint::Timer::default();
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        poll.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(80),
            move || {
                let Some(ui) = weak.upgrade() else { return };
                while let Ok(ev) = rx.try_recv() {
                    state::handle_event(&ui, &st, ev);
                }
            },
        );
    }
    // Periodic device refresh.
    let refresh = slint::Timer::default();
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        refresh.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(4),
            move || {
                if let Some(ui) = weak.upgrade() {
                    state::request_refresh(&ui, &st);
                }
            },
        );
    }
    state::request_refresh(&ui, &st);
    let r = ui.run();
    bt.lock().unwrap_or_else(|e| e.into_inner()).stop_all();
    r
}

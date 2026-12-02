//! Background worker: runs blocking SDK operations off the UI thread.

use devman_core::bridge::DeviceDefinition;
use devman_core::{
    AdbDevice, AvdRepository, DeviceBridge, ImageCatalog, LaunchOptions, SdkBridge, SystemImage, VirtualDevice,
};
use devman_core::installer::{self, JdkPackage, Manifest, SdkInstaller, UreqDownloader};
use devman_core::SystemRunner;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::Arc;

pub enum Cmd {
    Refresh,
    Launch(String, LaunchOptions),
    Stop(String),
    Delete(String),
    Duplicate(String, String),
    UpdateConfig(String, BTreeMap<String, String>),
    Snapshots(String),
    DeleteSnapshot(String, String),
    CreateAvd { name: String, image: String, device: String, extra: BTreeMap<String, String> },
    Disconnect(String),
    DeviceProps(String),
    LoadWizardData,
    ListImages,
    InstallImage(String),
    Pair(String, String),
    Connect(String),
    FetchSetupInfo { need_jdk: bool },
}

pub enum Event {
    Refreshed { virtuals: Vec<VirtualDevice>, physical: Vec<AdbDevice>, adb_error: Option<String> },
    Status(String),
    Error(String),
    Snapshots(String, Vec<String>),
    Defs(Vec<DeviceDefinition>),
    Images(Vec<SystemImage>),
    Progress(String),
    Props(String, devman_core::DeviceProps),
    SetupInfo { manifest: Manifest, jdk: Option<JdkPackage> },
    SetupProgress { label: String, done: u64, total: Option<u64> },
    SetupLog(String),
    SetupDone(Result<(), String>),
}

pub fn spawn(bridge: Arc<SdkBridge>, cmd: Cmd, tx: Sender<Event>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let send = |e: Event| {
            let _ = tx.send(e);
            ctx.request_repaint();
        };
        let ok = |r: std::io::Result<()>, msg: String| match r {
            Ok(()) => send(Event::Status(msg)),
            Err(e) => send(Event::Error(e.to_string())),
        };
        match cmd {
            Cmd::Refresh => {
                let virtuals = bridge.list_virtual();
                let physical = bridge.list_devices();
                let adb_error = physical.as_ref().err().map(|e| e.to_string());
                match virtuals {
                    Ok(virtuals) => send(Event::Refreshed {
                        virtuals,
                        physical: physical.unwrap_or_default(),
                        adb_error,
                    }),
                    Err(e) => send(Event::Error(e.to_string())),
                }
            }
            Cmd::Launch(n, o) => ok(bridge.launch(&n, &o), format!("{n} を起動しました")),
            Cmd::Stop(s) => ok(bridge.stop(&s), format!("{s} を停止しました")),
            Cmd::Delete(n) => ok(bridge.delete_avd(&n), format!("{n} を削除しました")),
            Cmd::Duplicate(a, b) => ok(bridge.duplicate_avd(&a, &b).map(|_| ()), format!("{b} を作成しました")),
            Cmd::UpdateConfig(n, u) => ok(bridge.update_avd_config(&n, &u), format!("{n} の設定を保存しました")),
            Cmd::Snapshots(n) => match bridge.list_snapshots(&n) {
                Ok(v) => send(Event::Snapshots(n, v)),
                Err(e) => send(Event::Error(e.to_string())),
            },
            Cmd::DeleteSnapshot(n, s) => {
                let r = bridge.delete_snapshot(&n, &s);
                ok(r, format!("スナップショット {s} を削除しました"));
                if let Ok(v) = bridge.list_snapshots(&n) {
                    send(Event::Snapshots(n, v));
                }
            }
            Cmd::CreateAvd { name, image, device, extra } => match bridge.create_avd(&name, &image, &device) {
                Ok(_) => {
                    // avdmanager normalizes the name; settings are applied on top.
                    let r = if extra.is_empty() { Ok(()) } else { bridge.update_avd_config(&name, &extra) };
                    match r {
                        Ok(()) => send(Event::Status(format!("{name} を作成しました"))),
                        Err(e) => send(Event::Error(format!("{name} は作成しましたが設定の反映に失敗: {e}"))),
                    }
                }
                Err(e) => send(Event::Error(e.to_string())),
            },
            Cmd::Disconnect(s) => match bridge.disconnect(&s) {
                Ok(m) => send(Event::Status(m)),
                Err(e) => send(Event::Error(e.to_string())),
            },
            Cmd::DeviceProps(s) => {
                if let Ok(p) = bridge.device_props(&s) {
                    send(Event::Props(s, p));
                }
            }
            Cmd::LoadWizardData => {
                match bridge.list_device_definitions() {
                    Ok(d) => send(Event::Defs(d)),
                    Err(e) => send(Event::Error(e.to_string())),
                }
                match bridge.list_images() {
                    Ok(i) => send(Event::Images(i)),
                    Err(e) => send(Event::Error(e.to_string())),
                }
            }
            Cmd::ListImages => match bridge.list_images() {
                Ok(i) => send(Event::Images(i)),
                Err(e) => send(Event::Error(e.to_string())),
            },
            Cmd::InstallImage(p) => {
                let r = bridge.install_image(&p, &mut |l| send(Event::Progress(l.to_string())));
                ok(r, format!("{p} をインストールしました"));
                if let Ok(i) = bridge.list_images() {
                    send(Event::Images(i));
                }
            }
            Cmd::Pair(hp, code) => match bridge.pair(&hp, &code) {
                Ok(m) => send(Event::Status(m)),
                Err(e) => send(Event::Error(e.to_string())),
            },
            Cmd::FetchSetupInfo { need_jdk } => {
                let http = UreqDownloader;
                let manifest = installer::fetch_manifest(&http);
                let jdk = if need_jdk { installer::fetch_jdk(&http).map(Some) } else { Ok(None) };
                match (manifest, jdk) {
                    (Ok(manifest), Ok(jdk)) => send(Event::SetupInfo { manifest, jdk }),
                    (Err(e), _) | (_, Err(e)) => send(Event::Error(e.to_string())),
                }
            }
            Cmd::Connect(hp) => match bridge.connect(&hp) {
                Ok(m) => send(Event::Status(m)),
                Err(e) => send(Event::Error(e.to_string())),
            },
        }
    });
}

pub struct SetupJob {
    pub runner: Arc<SystemRunner>,
    pub manifest: Manifest,
    pub jdk: Option<JdkPackage>,
    pub sdk_root: PathBuf,
    pub jdk_dir: PathBuf,
}

/// Install JDK (optional), command-line tools, accept licenses, then
/// platform-tools and emulator. Call only after the user accepted the licenses.
pub fn spawn_setup(job: SetupJob, tx: Sender<Event>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let send = |e: Event| {
            let _ = tx.send(e);
            ctx.request_repaint();
        };
        let http = UreqDownloader;
        let res = (|| -> std::io::Result<()> {
            if let Some(j) = &job.jdk {
                send(Event::SetupLog("JDK をダウンロード中…".into()));
                installer::install_jdk(&http, j, &job.jdk_dir, &mut |d, t| {
                    send(Event::SetupProgress { label: "JDK".into(), done: d, total: t })
                })?;
            }
            if let Some(h) = installer::local_java_home(&job.jdk_dir) {
                job.runner.set_java_home(Some(h));
            }
            std::fs::create_dir_all(&job.sdk_root)?;
            let inst = SdkInstaller { http: &http, runner: &*job.runner, root: job.sdk_root.clone() };
            send(Event::SetupLog("Command-line Tools をダウンロード中…".into()));
            inst.install_cmdline_tools(&job.manifest, &mut |d, t| {
                send(Event::SetupProgress { label: "Command-line Tools".into(), done: d, total: t })
            })?;
            send(Event::SetupLog("ライセンスを処理中…".into()));
            inst.accept_licenses()?;
            send(Event::SetupLog("platform-tools / emulator をインストール中…".into()));
            inst.install_packages(&["platform-tools", "emulator"], &mut |l| send(Event::SetupLog(l.to_string())))
        })();
        send(Event::SetupDone(res.map_err(|e| e.to_string())));
    });
}

//! Background worker: runs blocking SDK operations off the UI thread.

use devman_core::bridge::DeviceDefinition;
use devman_core::cache;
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
    CreateAvd { name: String, image: String, install_image: bool, device: String, extra: BTreeMap<String, String> },
    Disconnect(String),
    DeviceProps(String),
    LoadWizardData,
    ListImages,
    InstallImage(String),
    Pair(String, String),
    Connect(String),
    FetchSetupInfo { need_sdk: bool, need_jdk: bool },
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
    SetupInfo { manifest: Option<Manifest>, jdk: Option<JdkPackage> },
    SetupProgress { label: String, done: u64, total: Option<u64> },
    SetupLog(String),
    SetupDone(Result<(), String>),
    /// Popup state while a system image is downloaded and the AVD created.
    Download { text: String, pct: Option<f32>, done: bool, error: Option<String> },
}

/// `... 42% ...` in a tool output line → 0.42.
fn percent_of(line: &str) -> Option<f32> {
    let end = line.find('%')?;
    let digits: String = line[..end].chars().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
    digits.parse::<f32>().ok().map(|p| (p / 100.0).clamp(0.0, 1.0))
}

pub fn spawn(bridge: Arc<SdkBridge>, cmd: Cmd, tx: Sender<Event>) {
    std::thread::spawn(move || {
        let send = |e: Event| {
            let _ = tx.send(e);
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
            Cmd::CreateAvd { name, image, install_image, device, extra } => {
                // Only the selected image is downloaded, and only when missing.
                let dl = |text: String, pct: Option<f32>, done: bool, error: Option<String>| {
                    if install_image {
                        send(Event::Download { text, pct, done, error });
                    }
                };
                if install_image {
                    dl(format!("{image} をダウンロード中…"), None, false, None);
                    if let Err(e) = bridge.install_image(&image, &mut |l| dl(l.to_string(), percent_of(l), false, None)) {
                        let msg = format!("システムイメージの取得に失敗: {e}");
                        dl(String::new(), None, false, Some(msg.clone()));
                        send(Event::Error(msg));
                        return;
                    }
                    dl("AVD を作成中…".into(), None, false, None);
                }
                match bridge.create_avd(&name, &image, &device) {
                Ok(_) => {
                    // avdmanager normalizes the name; settings are applied on top.
                    let r = if extra.is_empty() { Ok(()) } else { bridge.update_avd_config(&name, &extra) };
                    match r {
                        Ok(()) => {
                            dl(String::new(), None, true, None);
                            send(Event::Status(format!("{name} を作成しました")))
                        }
                        Err(e) => {
                            dl(String::new(), None, true, None);
                            send(Event::Error(format!("{name} は作成しましたが設定の反映に失敗: {e}")))
                        }
                    }
                }
                Err(e) => {
                    dl(String::new(), None, false, Some(e.to_string()));
                    send(Event::Error(e.to_string()))
                }
                }
            }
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
                let cache = bridge.log_dir.parent().unwrap_or(&bridge.log_dir).join("cache");
                let (cd, ci) = (cache::load_defs(&cache), cache::load_images(&cache));
                if !cd.is_empty() {
                    send(Event::Defs(cd));
                }
                if !ci.is_empty() {
                    send(Event::Images(ci));
                }
                match bridge.list_device_definitions() {
                    Ok(d) => {
                        let _ = cache::save_defs(&cache, &d);
                        send(Event::Defs(d));
                    }
                    Err(e) => send(Event::Error(e.to_string())),
                }
                match bridge.list_images_streaming(&mut |l| send(Event::Progress(l.to_string()))) {
                    Ok(i) => {
                        let _ = cache::save_images(&cache, &i);
                        send(Event::Images(i));
                    }
                    Err(e) => send(Event::Error(e.to_string())),
                }
            }
            Cmd::ListImages => match bridge.list_images_streaming(&mut |l| send(Event::Progress(l.to_string()))) {
                Ok(i) => {
                    let cache = bridge.log_dir.parent().unwrap_or(&bridge.log_dir).join("cache");
                    let _ = cache::save_images(&cache, &i);
                    send(Event::Images(i));
                }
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
            Cmd::FetchSetupInfo { need_sdk, need_jdk } => {
                let http = UreqDownloader;
                let manifest = if need_sdk { installer::fetch_manifest(&http).map(Some) } else { Ok(None) };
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
    /// Install the Android command-line tools (+ platform-tools, emulator).
    pub manifest: Option<Manifest>,
    pub jdk: Option<JdkPackage>,
    /// Install the Visual C++ runtime (Windows).
    pub vcredist: bool,
    pub sdk_root: PathBuf,
    pub jdk_dir: PathBuf,
}

/// Install the requested components. Call only after the user accepted each
/// component's license individually.
pub fn spawn_setup(job: SetupJob, tx: Sender<Event>) {
    std::thread::spawn(move || {
        let send = |e: Event| {
            let _ = tx.send(e);
        };
        let http = UreqDownloader;
        let progress = |label: &str| {
            let (tx, label) = (tx.clone(), label.to_string());
            move |d: u64, t: Option<u64>| {
                let _ = tx.send(Event::SetupProgress { label: label.clone(), done: d, total: t });
            }
        };
        let res = (|| -> std::io::Result<()> {
            if job.vcredist {
                send(Event::SetupLog("Visual C++ ランタイムをダウンロード中…（インストール時に管理者権限の確認が出ます）".into()));
                let work = job.sdk_root.parent().unwrap_or(&job.sdk_root).join(".vcredist");
                installer::install_vcredist(&http, &*job.runner, &work, &mut progress("Visual C++ ランタイム"), &mut |m| send(Event::SetupLog(m.to_string())))?;
                if installer::needs_vcredist() {
                    send(Event::SetupLog(format!("注意: インストーラーは成功を返しましたが、ランタイムがまだ見つかりません。ログ: {}", work.join("vcredist.log").display())));
                } else {
                    send(Event::SetupLog("Visual C++ ランタイムをインストールしました".into()));
                }
            }
            if let Some(j) = &job.jdk {
                send(Event::SetupLog("JDK をダウンロード中…".into()));
                installer::install_jdk(&http, j, &job.jdk_dir, &mut progress("JDK"))?;
                send(Event::SetupLog("JDK をインストールしました".into()));
            }
            if let Some(h) = installer::local_java_home(&job.jdk_dir) {
                job.runner.set_java_home(Some(h));
            }
            if let Some(manifest) = &job.manifest {
                std::fs::create_dir_all(&job.sdk_root)?;
                let inst = SdkInstaller { http: &http, runner: &*job.runner, root: job.sdk_root.clone() };
                send(Event::SetupLog("Command-line Tools をダウンロード中…".into()));
                inst.install_cmdline_tools(manifest, &mut progress("Command-line Tools"))?;
                send(Event::SetupLog("ライセンスを処理中…".into()));
                inst.accept_licenses()?;
                send(Event::SetupLog("platform-tools / emulator をインストール中…".into()));
                inst.install_packages(&["platform-tools", "emulator"], &mut |l| send(Event::SetupLog(l.to_string())))?;
            }
            Ok(())
        })();
        send(Event::SetupDone(res.map_err(|e| e.to_string())));
    });
}

#[cfg(test)]
mod tests {
    use super::percent_of;

    #[test]
    fn parses_percent() {
        assert_eq!(percent_of("[=====   ] 42% Downloading x"), Some(0.42));
        assert_eq!(percent_of("100% done"), Some(1.0));
        assert_eq!(percent_of("no number"), None);
    }
}

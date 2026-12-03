//! Background worker: runs blocking SDK operations off the UI thread.

use devman_core::bridge::DeviceDefinition;
use devman_core::cache;
use devman_core::installer::{
    self, JdkPackage, Manifest, SdkInstaller, UreqDownloader, VcRedistPackage,
};
use devman_core::SystemRunner;
use devman_core::{
    AdbDevice, ArmSupport, Availability, AvdRepository, DeviceBridge, ImageCatalog, SdkBridge,
    SystemImage, VirtualDevice, VmKey,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::Arc;

pub enum Cmd {
    Refresh,
    Stop(String),
    Delete(String),
    Duplicate(String, String),
    UpdateConfig(String, BTreeMap<String, String>),
    Snapshots(String),
    DeleteSnapshot(String, String),
    CreateAvd {
        job: u64,
        name: String,
        image: String,
        install_image: bool,
        device: String,
        extra: BTreeMap<String, String>,
    },
    Disconnect(String),
    DeviceProps(String),
    LoadWizardData,
    ListImages,
    InstallImage(String),
    Pair(String, String),
    Connect(String),
    MeasureDisk,
    FetchSetupInfo {
        need_sdk: bool,
        need_jdk: bool,
        need_vc: bool,
    },
}

#[derive(Debug, Clone)]
pub enum DlState {
    Queued,
    Running { text: String, pct: Option<f32> },
    Creating,
    Done,
    Failed(String),
}

/// SDK installs run one at a time: concurrent sdkmanager runs on one SDK root
/// can corrupt each other's temporary files.
static INSTALL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub enum Event {
    Refreshed {
        virtuals: Vec<VirtualDevice>,
        physical: Vec<AdbDevice>,
        adb_error: Option<String>,
    },
    Status(String),
    Error(String),
    Snapshots(String, Vec<String>),
    Defs(Vec<DeviceDefinition>),
    Images(Vec<SystemImage>),
    Progress(String),
    Props(String, devman_core::DeviceProps),
    SetupInfo {
        manifest: Option<Manifest>,
        jdk: Option<JdkPackage>,
        vc: Option<VcRedistPackage>,
    },
    SetupProgress {
        label: String,
        done: u64,
        total: Option<u64>,
    },
    SetupLog(String),
    SetupDone(Result<(), String>),
    /// Current size of the SDK and AVD folders (settings dialog).
    DiskUsage(Vec<(PathBuf, u64)>),
    /// Popup state while a system image is downloaded and the AVD created.
    Download {
        job: u64,
        name: String,
        state: DlState,
    },
    /// QEMU VMs (running?) and containers (running? `None` = unknown).
    Others {
        qemu: Vec<(devman_core::qemu::QemuVm, bool)>,
        containers: Vec<(devman_core::container::ContainerVm, Option<bool>)>,
        error: Option<String>,
    },
    /// Host checks for the diagnostics and the wizard's method cards.
    HostInfo {
        lines: Vec<String>,
        accel: bool,
        qemu: Availability,
        container: Availability,
    },
    /// ARM support checked on a running device (`gen` discards stale results).
    ArmChecked {
        key: VmKey,
        gen: u64,
        support: ArmSupport,
    },
    /// The package has no native code for the device: ask before installing.
    ApkMismatch {
        serial: String,
        path: PathBuf,
        abis: Vec<String>,
        device: Vec<String>,
    },
    /// Text to show in the log window.
    Text {
        title: String,
        text: String,
    },
    FeatureResult(Result<String, String>),
    Webcams(Vec<String>),
    CtrSize(String, String),
    BtStatus {
        python: Option<PathBuf>,
        installed: bool,
        emulator: Option<String>,
    },
    BtLog(String),
    BtDongles(Result<Vec<devman_core::btbridge::Dongle>, String>),
}

/// Turn a raw sdkmanager progress line into a readable one:
/// `...repository/sys-img/android/x86_64-36_r02.zip [####.]  99% ( 804.0 MB/ 805.1 MB) ETA:    1s`
/// → `ダウンロード中: x86_64-36_r02.zip  99%（804.0 MB / 805.1 MB）残り 1s`.
/// Lines that are not progress bars are returned unchanged.
fn friendly_line(line: &str) -> String {
    let Some(open) = line.find('[') else {
        return line.to_string();
    };
    let Some(close) = line[open..].find(']').map(|c| c + open) else {
        return line.to_string();
    };
    let label = line[..open].trim();
    let rest = line[close + 1..].trim();
    let Some(pct_end) = rest.find('%') else {
        return line.to_string();
    };
    let pct = rest[..pct_end].trim();
    if pct.is_empty() || !pct.chars().all(|c| c.is_ascii_digit()) {
        return line.to_string();
    }
    let sizes = rest.find('(').and_then(|a| {
        rest[a..].find(')').map(|b| {
            rest[a + 1..a + b]
                .split('/')
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(" / ")
        })
    });
    let eta = rest
        .split("ETA:")
        .nth(1)
        .map(str::trim)
        .filter(|e| !e.is_empty() && !e.chars().all(|c| c == '-'));
    let (verb, name) = match label.strip_prefix("Unzipping") {
        Some(n) => ("展開中", n.trim().trim_end_matches('.')),
        None => (
            "ダウンロード中",
            label
                .trim_start_matches('.')
                .rsplit('/')
                .next()
                .unwrap_or(label),
        ),
    };
    let mut out = format!("{verb}: {name}  {pct}%");
    if let Some(sz) = sizes {
        out.push_str(&format!("（{sz}）"));
    }
    if let Some(e) = eta {
        out.push_str(&format!(" 残り {e}"));
    }
    out
}

/// `... 42% ...` in a tool output line → 0.42.
fn percent_of(line: &str) -> Option<f32> {
    let end = line.find('%')?;
    let digits: String = line[..end]
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits
        .parse::<f32>()
        .ok()
        .map(|p| (p / 100.0).clamp(0.0, 1.0))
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
            Cmd::Stop(s) => ok(bridge.stop(&s), format!("{s} を停止しました")),
            Cmd::Delete(n) => ok(bridge.delete_avd(&n), format!("{n} を削除しました")),
            Cmd::Duplicate(a, b) => ok(
                bridge.duplicate_avd(&a, &b).map(|_| ()),
                format!("{b} を作成しました"),
            ),
            Cmd::UpdateConfig(n, u) => ok(
                bridge.update_avd_config(&n, &u),
                format!("{n} の設定を保存しました"),
            ),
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
            Cmd::CreateAvd {
                job,
                name,
                image,
                install_image,
                device,
                extra,
            } => {
                let dl = |state: DlState| {
                    if install_image {
                        send(Event::Download {
                            job,
                            name: name.clone(),
                            state,
                        });
                    }
                };
                // Refuse up front if the new AVD (its SD card and configuration)
                // would not fit.
                let avd_bytes = devman_core::settings::avd_creation_bytes(&extra);
                let room = || bridge.ensure_room(avd_bytes);
                if let Err(e) = room() {
                    dl(DlState::Failed(e.to_string()));
                    send(Event::Error(e.to_string()));
                    return;
                }
                // Only the selected image is downloaded, and only when missing.
                let _guard;
                if install_image {
                    dl(DlState::Queued);
                    _guard = INSTALL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    if !bridge.image_installed(&image) {
                        dl(DlState::Running {
                            text: format!("{image} をダウンロード中…"),
                            pct: None,
                        });
                        // The download keeps the AVD's room free, so it stops as
                        // soon as image + AVD cannot both fit.
                        if let Err(e) =
                            bridge.install_image_reserving(&image, avd_bytes, &mut |l| {
                                dl(DlState::Running {
                                    text: friendly_line(l),
                                    pct: percent_of(l),
                                })
                            })
                        {
                            let msg = format!("システムイメージの取得に失敗: {e}");
                            dl(DlState::Failed(msg.clone()));
                            send(Event::Error(msg));
                            return;
                        }
                    }
                    dl(DlState::Creating);
                }
                // The image may have used up the room the AVD needs.
                if let Err(e) = room() {
                    dl(DlState::Failed(e.to_string()));
                    send(Event::Error(e.to_string()));
                    return;
                }
                match bridge.create_avd(&name, &image, &device) {
                    Ok(_) => {
                        // avdmanager normalizes the name; settings are applied on top.
                        let r = if extra.is_empty() {
                            Ok(())
                        } else {
                            bridge.update_avd_config(&name, &extra)
                        };
                        dl(DlState::Done);
                        match r {
                            Ok(()) => send(Event::Status(format!("{name} を作成しました"))),
                            Err(e) => send(Event::Error(format!(
                                "{name} は作成しましたが設定の反映に失敗: {e}"
                            ))),
                        }
                    }
                    Err(e) => {
                        dl(DlState::Failed(e.to_string()));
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
                let cache = bridge
                    .log_dir
                    .parent()
                    .unwrap_or(&bridge.log_dir)
                    .join("cache");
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
            Cmd::ListImages => {
                match bridge.list_images_streaming(&mut |l| send(Event::Progress(l.to_string()))) {
                    Ok(i) => {
                        let cache = bridge
                            .log_dir
                            .parent()
                            .unwrap_or(&bridge.log_dir)
                            .join("cache");
                        let _ = cache::save_images(&cache, &i);
                        send(Event::Images(i));
                    }
                    Err(e) => send(Event::Error(e.to_string())),
                }
            }
            Cmd::InstallImage(p) => {
                let guard = INSTALL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let r = bridge.install_image(&p, &mut |l| send(Event::Progress(l.to_string())));
                drop(guard);
                ok(r, format!("{p} をインストールしました"));
                if let Ok(i) = bridge.list_images() {
                    send(Event::Images(i));
                }
            }
            Cmd::Pair(hp, code) => match bridge.pair(&hp, &code) {
                Ok(m) => send(Event::Status(m)),
                Err(e) => send(Event::Error(e.to_string())),
            },
            Cmd::FetchSetupInfo {
                need_sdk,
                need_jdk,
                need_vc,
            } => {
                let http = UreqDownloader;
                let manifest = if need_sdk {
                    installer::fetch_manifest(&http).map(Some)
                } else {
                    Ok(None)
                };
                let jdk = if need_jdk {
                    installer::fetch_jdk(&http).map(Some)
                } else {
                    Ok(None)
                };
                let vc = if need_vc {
                    installer::fetch_vcredist(&http).map(Some)
                } else {
                    Ok(None)
                };
                match (manifest, jdk, vc) {
                    (Ok(manifest), Ok(jdk), Ok(vc)) => send(Event::SetupInfo { manifest, jdk, vc }),
                    (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                        send(Event::Error(e.to_string()))
                    }
                }
            }
            Cmd::MeasureDisk => send(Event::DiskUsage(bridge.disk_usage())),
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
    pub vcredist: Option<VcRedistPackage>,
    pub sdk_root: PathBuf,
    pub jdk_dir: PathBuf,
    /// Upper bound for the SDK and AVD folders together (`None` = unlimited).
    pub size_limit: Option<u64>,
    /// AVD folder, counted toward `size_limit`.
    pub avd_home: PathBuf,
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
                let _ = tx.send(Event::SetupProgress {
                    label: label.clone(),
                    done: d,
                    total: t,
                });
            }
        };
        let res = (|| -> std::io::Result<()> {
            if let Some(vc) = &job.vcredist {
                send(Event::SetupLog("Visual C++ ランタイムをダウンロード中…（インストール時に管理者権限の確認が出ます）".into()));
                let work = job
                    .sdk_root
                    .parent()
                    .unwrap_or(&job.sdk_root)
                    .join(".vcredist");
                installer::install_vcredist(
                    &http,
                    &*job.runner,
                    vc,
                    &work,
                    &mut progress("Visual C++ ランタイム"),
                    &mut |m| send(Event::SetupLog(m.to_string())),
                )?;
                if installer::needs_vcredist() {
                    send(Event::SetupLog(format!("注意: インストーラーは成功を返しましたが、ランタイムがまだ見つかりません。ログ: {}", work.join("vcredist.log").display())));
                } else {
                    send(Event::SetupLog(
                        "Visual C++ ランタイムをインストールしました".into(),
                    ));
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
                let inst = SdkInstaller {
                    http: &http,
                    runner: &*job.runner,
                    root: job.sdk_root.clone(),
                    size_limit: job.size_limit,
                    also_counted: vec![job.avd_home.clone()],
                };
                send(Event::SetupLog(
                    "Command-line Tools をダウンロード中…".into(),
                ));
                inst.install_cmdline_tools(manifest, &mut progress("Command-line Tools"))?;
                send(Event::SetupLog("ライセンスを処理中…".into()));
                inst.accept_licenses()?;
                send(Event::SetupLog(
                    "platform-tools / emulator をインストール中…".into(),
                ));
                inst.install_packages(&["platform-tools", "emulator"], &mut |l| {
                    send(Event::SetupLog(l.to_string()))
                })?;
            }
            Ok(())
        })();
        send(Event::SetupDone(res.map_err(|e| e.to_string())));
    });
}

#[cfg(test)]
mod tests {
    use super::{friendly_line, percent_of};

    #[test]
    fn friendly_progress_lines() {
        assert_eq!(
            friendly_line("...google.com/android/repository/sys-img/android/x86_64-36_r02.zip [#########.]  99% ( 804.0 MB/ 805.1 MB) ETA:    1s"),
            "ダウンロード中: x86_64-36_r02.zip  99%（804.0 MB / 805.1 MB） 残り 1s"
        );
        assert_eq!(
            friendly_line("Unzipping system-images/android-36/default/x86_64... [####]   1% (  23.1 MB/   1.9 GB) ETA: -----"),
            "展開中: system-images/android-36/default/x86_64  1%（23.1 MB / 1.9 GB）"
        );
        assert_eq!(friendly_line("Warning: something"), "Warning: something");
    }

    #[test]
    fn parses_percent() {
        assert_eq!(percent_of("[=====   ] 42% Downloading x"), Some(0.42));
        assert_eq!(percent_of("100% done"), Some(1.0));
        assert_eq!(percent_of("no number"), None);
    }
}

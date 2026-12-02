//! Background worker: runs blocking SDK operations off the UI thread.

use devman_core::bridge::DeviceDefinition;
use devman_core::{
    AdbDevice, AvdRepository, DeviceBridge, ImageCatalog, LaunchOptions, SdkBridge, SystemImage, VirtualDevice,
};
use std::collections::BTreeMap;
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
    CreateAvd { name: String, image: String, device: String },
    LoadWizardData,
    ListImages,
    InstallImage(String),
    Pair(String, String),
    Connect(String),
}

pub enum Event {
    Refreshed { virtuals: Vec<VirtualDevice>, physical: Vec<AdbDevice>, adb_error: Option<String> },
    Status(String),
    Error(String),
    Snapshots(String, Vec<String>),
    Defs(Vec<DeviceDefinition>),
    Images(Vec<SystemImage>),
    Progress(String),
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
            Cmd::CreateAvd { name, image, device } => match bridge.create_avd(&name, &image, &device) {
                Ok(_) => send(Event::Status(format!("{name} を作成しました"))),
                Err(e) => send(Event::Error(e.to_string())),
            },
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
            Cmd::Connect(hp) => match bridge.connect(&hp) {
                Ok(m) => send(Event::Status(m)),
                Err(e) => send(Event::Error(e.to_string())),
            },
        }
    });
}

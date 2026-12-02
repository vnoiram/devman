use crate::worker::{spawn, spawn_setup, Cmd, Event, SetupJob};
use devman_core::installer::{self, JdkPackage, Manifest};
use devman_core::{Diagnostics, Env, SystemRunner};
use devman_core::bridge::DeviceDefinition;
use devman_core::{AdbDevice, DeviceBridge, DeviceState, LaunchOptions, SdkBridge, SystemImage, VirtualDevice};
use eframe::egui;
use std::collections::BTreeMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const REFRESH_EVERY: Duration = Duration::from_secs(4);

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Virtual,
    Physical,
    Images,
    Pair,
}

struct EditState {
    name: String,
    ram: String,
    storage: String,
    gpu: String,
}

#[derive(Default)]
struct WizardState {
    open: bool,
    name: String,
    device: usize,
    image: usize,
}

fn java_missing_for(env: &Env) -> bool {
    let jh = std::env::var_os("JAVA_HOME").map(std::path::PathBuf::from);
    let local = env.bundled_jdk_dir().and_then(|d| installer::local_java_home(&d));
    !(local.is_some() || installer::java_available(jh.as_deref(), std::env::var_os("PATH").as_deref()))
}

#[derive(Default)]
struct SetupState {
    open: bool,
    loading: bool,
    running: bool,
    accepted: bool,
    info: Option<(Manifest, Option<JdkPackage>)>,
    progress: Option<(String, u64, Option<u64>)>,
    log: Vec<String>,
    error: Option<String>,
}

pub struct App {
    runner: Arc<SystemRunner>,
    env: Env,
    setup: SetupState,
    java_missing: bool,
    bridge: Arc<SdkBridge>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    tab: Tab,
    virtuals: Vec<VirtualDevice>,
    physical: Vec<AdbDevice>,
    adb_error: Option<String>,
    status: String,
    last_refresh: Instant,
    refreshing: bool,
    edit: Option<EditState>,
    dup: Option<(String, String)>,
    confirm_delete: Option<String>,
    snapshots: Option<(String, Vec<String>)>,
    log_view: Option<String>,
    wizard: WizardState,
    defs: Vec<DeviceDefinition>,
    images: Vec<SystemImage>,
    progress: Vec<String>,
    pair_addr: String,
    pair_code: String,
    connect_addr: String,
}

impl App {
    pub fn new(bridge: Arc<SdkBridge>, runner: Arc<SystemRunner>, env: Env) -> Self {
        let (tx, rx) = channel();
        let java_missing = java_missing_for(&env);
        Self {
            runner,
            env,
            setup: SetupState::default(),
            java_missing,
            bridge,
            tx,
            rx,
            tab: Tab::Virtual,
            virtuals: vec![],
            physical: vec![],
            adb_error: None,
            status: String::new(),
            last_refresh: Instant::now() - REFRESH_EVERY,
            refreshing: false,
            edit: None,
            dup: None,
            confirm_delete: None,
            snapshots: None,
            log_view: None,
            wizard: WizardState::default(),
            defs: vec![],
            images: vec![],
            progress: vec![],
            pair_addr: String::new(),
            pair_code: String::new(),
            connect_addr: String::new(),
        }
    }

    fn send(&self, ctx: &egui::Context, cmd: Cmd) {
        spawn(self.bridge.clone(), cmd, self.tx.clone(), ctx.clone());
    }

    fn drain(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::Refreshed { virtuals, physical, adb_error } => {
                    self.virtuals = virtuals;
                    self.physical = physical;
                    self.adb_error = adb_error;
                    self.refreshing = false;
                }
                Event::Status(s) => {
                    self.status = s;
                    self.last_refresh = Instant::now() - REFRESH_EVERY; // refresh soon
                }
                Event::Error(e) => {
                    if self.setup.loading {
                        self.setup.loading = false;
                        self.setup.error = Some(e.clone());
                    }
                    self.status = format!("エラー: {e}");
                    self.refreshing = false;
                }
                Event::Snapshots(n, v) => self.snapshots = Some((n, v)),
                Event::Defs(d) => self.defs = d,
                Event::Images(i) => self.images = i,
                Event::SetupInfo { manifest, jdk } => {
                    self.setup.loading = false;
                    self.setup.info = Some((manifest, jdk));
                }
                Event::SetupProgress { label, done, total } => self.setup.progress = Some((label, done, total)),
                Event::SetupLog(l) => {
                    self.setup.progress = None;
                    self.setup.log.push(l);
                }
                Event::SetupDone(res) => {
                    self.setup.running = false;
                    self.setup.progress = None;
                    match res {
                        Ok(()) => {
                            let root = self.sdk_install_dir();
                            let diag = Diagnostics::detect(root.as_deref(), &self.env);
                            self.bridge = Arc::new(self.bridge.rebuild(diag));
                            self.java_missing = java_missing_for(&self.env);
                            self.setup.log.push("セットアップが完了しました。".into());
                            self.status = "SDK をセットアップしました".into();
                            self.last_refresh = Instant::now() - REFRESH_EVERY;
                        }
                        Err(e) => self.setup.error = Some(e),
                    }
                }
                Event::Progress(l) => {
                    self.progress.push(l);
                    if self.progress.len() > 200 {
                        self.progress.remove(0);
                    }
                }
            }
        }
        if !self.refreshing && self.last_refresh.elapsed() >= REFRESH_EVERY {
            self.refreshing = true;
            self.last_refresh = Instant::now();
            self.send(ctx, Cmd::Refresh);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn sdk_install_dir(&self) -> Option<std::path::PathBuf> {
        self.env.bundled_sdk_dir().map(|p| p.to_path_buf())
    }

    fn diagnostics_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let bridge = self.bridge.clone();
        let d = &bridge.diag;
        let problems = d.problems();
        let title = if problems.is_empty() { "診断: OK".to_string() } else { format!("診断: {} 件の問題", problems.len()) };
        egui::CollapsingHeader::new(title).default_open(!problems.is_empty()).show(ui, |ui| {
            match &d.sdk {
                Some(s) => ui.label(format!("SDK: {}", s.path.display())),
                None => ui.label("SDK: 未検出"),
            };
            match &d.avd_home {
                Some(p) => ui.label(format!("AVD ホーム: {}", p.display())),
                None => ui.label("AVD ホーム: 未検出"),
            };
            for t in &d.tools {
                match &t.path {
                    Some(p) => ui.label(format!("✔ {}: {}", t.tool.name(), p.display())),
                    None => ui.colored_label(egui::Color32::LIGHT_RED, format!("✘ {}: 未検出", t.tool.name())),
                };
            }
            for p in &problems {
                ui.colored_label(egui::Color32::YELLOW, p);
            }
            let java_missing = self.java_missing;
            if java_missing {
                ui.colored_label(egui::Color32::YELLOW, "Java が見つかりません（AVD 作成・イメージ導入に必要）");
            }
            let need_setup = !d.sdk_exists || d.tool(devman_core::sdk::Tool::SdkManager).is_none() || java_missing;
            if need_setup && ui.button("SDK / JDK をダウンロードしてセットアップ…").clicked() {
                self.setup = SetupState { open: true, loading: true, ..Default::default() };
                self.send(ctx, Cmd::FetchSetupInfo { need_jdk: java_missing });
            }
        });
    }

    fn virtual_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            if ui.button("＋ 新規 AVD").clicked() {
                self.wizard.open = true;
                self.send(ctx, Cmd::LoadWizardData);
            }
            if ui.button("↻ 更新").clicked() {
                self.last_refresh = Instant::now() - REFRESH_EVERY;
            }
        });
        ui.separator();
        if self.virtuals.is_empty() {
            ui.label("AVD がありません。");
        }
        let virtuals = self.virtuals.clone();
        egui::ScrollArea::vertical().show(ui, |ui| {
            for v in &virtuals {
                let a = &v.avd;
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        let (dot, color) = if v.running_serial.is_some() {
                            ("●", egui::Color32::LIGHT_GREEN)
                        } else {
                            ("○", egui::Color32::GRAY)
                        };
                        ui.colored_label(color, dot);
                        ui.strong(&a.display_name);
                        ui.label(format!(
                            "API {} · {} · {} · {}",
                            a.api.as_deref().unwrap_or("?"),
                            a.abi.as_deref().unwrap_or("?"),
                            a.resolution.map(|(w, h)| format!("{w}x{h}")).unwrap_or_else(|| "?".into()),
                            v.running_serial.as_deref().unwrap_or("停止中"),
                        ));
                    });
                    ui.horizontal_wrapped(|ui| {
                        match &v.running_serial {
                            Some(s) => {
                                if ui.button("■ 停止").clicked() {
                                    self.send(ctx, Cmd::Stop(s.clone()));
                                }
                            }
                            None => {
                                if ui.button("▶ 起動").clicked() {
                                    self.send(ctx, Cmd::Launch(a.name.clone(), LaunchOptions::default()));
                                }
                                if ui.button("Cold boot").clicked() {
                                    self.send(ctx, Cmd::Launch(a.name.clone(), LaunchOptions { cold_boot: true, ..Default::default() }));
                                }
                                if ui.button("Wipe data").clicked() {
                                    self.send(ctx, Cmd::Launch(a.name.clone(), LaunchOptions { wipe_data: true, ..Default::default() }));
                                }
                            }
                        }
                        if ui.button("編集").clicked() {
                            let g = |k: &str| a.config.get(k).cloned().unwrap_or_default();
                            self.edit = Some(EditState {
                                name: a.name.clone(),
                                ram: g("hw.ramSize"),
                                storage: g("disk.dataPartition.size"),
                                gpu: g("hw.gpu.mode"),
                            });
                        }
                        if ui.button("複製").clicked() {
                            self.dup = Some((a.name.clone(), format!("{}_copy", a.name)));
                        }
                        if ui.button("スナップショット").clicked() {
                            self.send(ctx, Cmd::Snapshots(a.name.clone()));
                        }
                        if ui.button("ログ").clicked() {
                            self.log_view = Some(a.name.clone());
                        }
                        if ui.button("削除").clicked() {
                            self.confirm_delete = Some(a.name.clone());
                        }
                    });
                });
            }
        });
    }

    fn physical_tab(&mut self, ui: &mut egui::Ui) {
        if let Some(e) = &self.adb_error {
            ui.colored_label(egui::Color32::LIGHT_RED, format!("adb: {e}"));
        }
        let devs: Vec<&AdbDevice> = self.physical.iter().filter(|d| !d.is_emulator()).collect();
        if devs.is_empty() {
            ui.label("接続中の物理デバイスはありません。");
        }
        egui::Grid::new("phys").striped(true).num_columns(3).show(ui, |ui| {
            ui.strong("Serial");
            ui.strong("Model");
            ui.strong("State");
            ui.end_row();
            for d in devs {
                ui.label(&d.serial);
                ui.label(d.model.as_deref().unwrap_or("-"));
                let (txt, c) = match d.state {
                    DeviceState::Device => ("device", egui::Color32::LIGHT_GREEN),
                    DeviceState::Unauthorized => ("unauthorized（端末側で許可）", egui::Color32::YELLOW),
                    DeviceState::Offline => ("offline", egui::Color32::LIGHT_RED),
                    DeviceState::Other => (d.raw_state.as_str(), egui::Color32::GRAY),
                };
                ui.colored_label(c, txt);
                ui.end_row();
            }
        });
    }

    fn images_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if ui.button("一覧を読み込む").clicked() {
            self.send(ctx, Cmd::ListImages);
        }
        ui.separator();
        let images = self.images.clone();
        egui::ScrollArea::vertical().max_height(ui.available_height() - 120.0).show(ui, |ui| {
            egui::Grid::new("imgs").striped(true).show(ui, |ui| {
                for i in &images {
                    ui.label(format!("API {}", i.api));
                    ui.label(&i.tag);
                    ui.label(&i.abi);
                    ui.label(&i.description);
                    if i.installed {
                        ui.label("導入済み");
                    } else if ui.button("インストール").clicked() {
                        self.progress.clear();
                        self.send(ctx, Cmd::InstallImage(i.package.clone()));
                    }
                    ui.end_row();
                }
            });
        });
        ui.separator();
        ui.label("進捗:");
        egui::ScrollArea::vertical().id_salt("progress").max_height(100.0).stick_to_bottom(true).show(ui, |ui| {
            for l in &self.progress {
                ui.monospace(l);
            }
        });
    }

    fn pair_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Wi-Fi ペアリング");
        ui.label("端末の「ワイヤレスデバッグ」→「ペア設定コードによるデバイスのペア設定」の値を入力します。");
        ui.horizontal(|ui| {
            ui.label("host:port");
            ui.text_edit_singleline(&mut self.pair_addr);
            ui.label("コード");
            ui.text_edit_singleline(&mut self.pair_code);
            if ui.button("ペアリング").clicked() {
                self.send(ctx, Cmd::Pair(self.pair_addr.trim().into(), self.pair_code.trim().into()));
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("接続 host:port");
            ui.text_edit_singleline(&mut self.connect_addr);
            if ui.button("接続").clicked() {
                self.send(ctx, Cmd::Connect(self.connect_addr.trim().into()));
            }
        });
    }

    fn setup_window(&mut self, ctx: &egui::Context) {
        if !self.setup.open {
            return;
        }
        let mut open = true;
        let mut start = false;
        let mb = |n: u64| n as f64 / 1_048_576.0;
        egui::Window::new("SDK セットアップ").open(&mut open).default_size([640.0, 480.0]).show(ctx, |ui| {
            let dest = self.sdk_install_dir().map(|p| p.display().to_string()).unwrap_or_default();
            ui.label(format!("インストール先: {dest}（devman のユーザーデータフォルダ）"));
            if self.setup.loading {
                ui.spinner();
                ui.label("ライセンス情報を取得中…");
            }
            if let Some(e) = &self.setup.error {
                ui.colored_label(egui::Color32::LIGHT_RED, format!("エラー: {e}"));
            }
            if let Some((m, jdk)) = &self.setup.info {
                ui.label(format!("Android SDK Command-line Tools（約 {:.0} MB）、platform-tools、emulator を導入します。", mb(m.cmdline_tools.size)));
                if let Some(j) = jdk {
                    ui.label(format!("加えて JDK（約 {:.0} MB）をデータフォルダ内の jdk に導入します。", mb(j.size)));
                    ui.label(installer::JDK_NOTICE);
                }
                ui.label("Android Software Development Kit License Agreement:");
                egui::ScrollArea::vertical().id_salt("lic").max_height(220.0).show(ui, |ui| {
                    ui.monospace(&m.license_text);
                });
                ui.add_enabled(!self.setup.running, egui::Checkbox::new(&mut self.setup.accepted, "上記のライセンス条項（Android SDK / JDK）に同意します"));
                if ui
                    .add_enabled(self.setup.accepted && !self.setup.running, egui::Button::new("ダウンロードしてインストール"))
                    .clicked()
                {
                    start = true;
                }
            }
            if let Some((label, done, total)) = &self.setup.progress {
                let frac = total.map(|t| *done as f32 / t.max(1) as f32).unwrap_or(0.0);
                ui.add(egui::ProgressBar::new(frac).text(format!("{label}: {:.0} MB", mb(*done))));
            }
            egui::ScrollArea::vertical().id_salt("setuplog").max_height(120.0).stick_to_bottom(true).show(ui, |ui| {
                for l in &self.setup.log {
                    ui.monospace(l);
                }
            });
        });
        if start {
            if let (Some((manifest, jdk)), Some(sdk_root)) = (self.setup.info.clone(), self.sdk_install_dir()) {
                if let Some(jdk_dir) = self.env.bundled_jdk_dir() {
                    self.setup.running = true;
                    self.setup.error = None;
                    spawn_setup(
                        SetupJob { runner: self.runner.clone(), manifest, jdk, sdk_root, jdk_dir },
                        self.tx.clone(),
                        ctx.clone(),
                    );
                }
            }
        }
        if !open && !self.setup.running {
            self.setup.open = false;
        }
    }

    fn windows_ui(&mut self, ctx: &egui::Context) {
        self.setup_window(ctx);
        // Edit config
        let mut close_edit = false;
        let mut save: Option<Cmd> = None;
        if let Some(e) = &mut self.edit {
            egui::Window::new(format!("編集: {}", e.name)).collapsible(false).show(ctx, |ui| {
                egui::Grid::new("edit").show(ui, |ui| {
                    ui.label("RAM (MB)");
                    ui.text_edit_singleline(&mut e.ram);
                    ui.end_row();
                    ui.label("ストレージ (例 6G)");
                    ui.text_edit_singleline(&mut e.storage);
                    ui.end_row();
                    ui.label("GPU モード");
                    egui::ComboBox::from_id_salt("gpu").selected_text(&e.gpu).show_ui(ui, |ui| {
                        for m in ["auto", "host", "swiftshader_indirect", "angle_indirect", "off"] {
                            ui.selectable_value(&mut e.gpu, m.to_string(), m);
                        }
                    });
                    ui.end_row();
                });
                ui.horizontal(|ui| {
                    if ui.button("保存").clicked() {
                        let mut u = BTreeMap::new();
                        for (k, v) in [("hw.ramSize", &e.ram), ("disk.dataPartition.size", &e.storage), ("hw.gpu.mode", &e.gpu)] {
                            if !v.trim().is_empty() {
                                u.insert(k.to_string(), v.trim().to_string());
                            }
                        }
                        save = Some(Cmd::UpdateConfig(e.name.clone(), u));
                        close_edit = true;
                    }
                    if ui.button("キャンセル").clicked() {
                        close_edit = true;
                    }
                });
            });
        }
        if let Some(c) = save {
            self.send(ctx, c);
        }
        if close_edit {
            self.edit = None;
        }

        // Duplicate
        let mut dup_done = false;
        let mut dup_cmd = None;
        if let Some((src, dst)) = &mut self.dup {
            egui::Window::new("AVD を複製").collapsible(false).show(ctx, |ui| {
                ui.label(format!("複製元: {src}"));
                ui.text_edit_singleline(dst);
                ui.horizontal(|ui| {
                    if ui.button("複製").clicked() {
                        dup_cmd = Some(Cmd::Duplicate(src.clone(), dst.trim().to_string()));
                        dup_done = true;
                    }
                    if ui.button("キャンセル").clicked() {
                        dup_done = true;
                    }
                });
            });
        }
        if let Some(c) = dup_cmd {
            self.send(ctx, c);
        }
        if dup_done {
            self.dup = None;
        }

        // Delete confirm
        if let Some(name) = self.confirm_delete.clone() {
            egui::Window::new("削除の確認").collapsible(false).show(ctx, |ui| {
                ui.label(format!("{name} を削除します。元に戻せません。"));
                ui.horizontal(|ui| {
                    if ui.button("削除").clicked() {
                        self.send(ctx, Cmd::Delete(name.clone()));
                        self.confirm_delete = None;
                    }
                    if ui.button("キャンセル").clicked() {
                        self.confirm_delete = None;
                    }
                });
            });
        }

        // Snapshots
        let mut close_snap = false;
        if let Some((name, list)) = self.snapshots.clone() {
            egui::Window::new(format!("スナップショット: {name}")).collapsible(false).show(ctx, |ui| {
                if list.is_empty() {
                    ui.label("スナップショットはありません。");
                }
                for s in &list {
                    ui.horizontal(|ui| {
                        ui.label(s);
                        if ui.button("この状態で起動").clicked() {
                            self.send(ctx, Cmd::Launch(name.clone(), LaunchOptions { snapshot: Some(s.clone()), ..Default::default() }));
                        }
                        if ui.button("削除").clicked() {
                            self.send(ctx, Cmd::DeleteSnapshot(name.clone(), s.clone()));
                        }
                    });
                }
                if ui.button("閉じる").clicked() {
                    close_snap = true;
                }
            });
        }
        if close_snap {
            self.snapshots = None;
        }

        // Log viewer
        if let Some(name) = self.log_view.clone() {
            let mut open = true;
            let path = self.bridge.log_path(&name);
            egui::Window::new(format!("ログ: {name}")).open(&mut open).default_size([640.0, 360.0]).show(ctx, |ui| {
                let text = std::fs::read_to_string(&path).unwrap_or_else(|_| "（ログがありません。devman から起動すると記録されます）".into());
                let tail: Vec<&str> = text.lines().rev().take(300).collect();
                egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                    for l in tail.iter().rev() {
                        ui.monospace(*l);
                    }
                });
            });
            if !open {
                self.log_view = None;
            }
        }

        // Create wizard
        if self.wizard.open {
            let mut close = false;
            let mut create = None;
            let installed: Vec<&SystemImage> = self.images.iter().filter(|i| i.installed).collect();
            egui::Window::new("新規 AVD").collapsible(false).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("名前");
                    ui.text_edit_singleline(&mut self.wizard.name);
                });
                let dsel = self.defs.get(self.wizard.device).map(|d| d.name.clone()).unwrap_or_else(|| "（選択）".into());
                egui::ComboBox::from_label("デバイス").selected_text(dsel).show_ui(ui, |ui| {
                    for (i, d) in self.defs.iter().enumerate() {
                        ui.selectable_value(&mut self.wizard.device, i, &d.name);
                    }
                });
                let isel = installed.get(self.wizard.image).map(|i| format!("API {} {} {}", i.api, i.tag, i.abi)).unwrap_or_else(|| "（導入済みイメージなし）".into());
                egui::ComboBox::from_label("システムイメージ").selected_text(isel).show_ui(ui, |ui| {
                    for (i, im) in installed.iter().enumerate() {
                        ui.selectable_value(&mut self.wizard.image, i, format!("API {} {} {}", im.api, im.tag, im.abi));
                    }
                });
                ui.label("未導入のイメージは「System Images」タブからインストールしてください。");
                ui.horizontal(|ui| {
                    let ready = !self.wizard.name.trim().is_empty() && installed.get(self.wizard.image).is_some();
                    if ui.add_enabled(ready, egui::Button::new("作成")).clicked() {
                        create = Some(Cmd::CreateAvd {
                            name: self.wizard.name.trim().to_string(),
                            image: installed[self.wizard.image].package.clone(),
                            device: self.defs.get(self.wizard.device).map(|d| d.id.clone()).unwrap_or_default(),
                        });
                        close = true;
                    }
                    if ui.button("キャンセル").clicked() {
                        close = true;
                    }
                });
            });
            if let Some(c) = create {
                self.send(ctx, c);
            }
            if close {
                self.wizard.open = false;
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frame(ctx);
    }
}

impl App {
    fn frame(&mut self, ctx: &egui::Context) {
        self.drain(ctx);
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            self.diagnostics_ui(ui, ctx);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Virtual, "Virtual");
                ui.selectable_value(&mut self.tab, Tab::Physical, "Physical");
                ui.selectable_value(&mut self.tab, Tab::Images, "System Images");
                ui.selectable_value(&mut self.tab, Tab::Pair, "Wi-Fi");
            });
        });
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.label(&self.status);
        });
        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Virtual => self.virtual_tab(ui, ctx),
            Tab::Physical => self.physical_tab(ui),
            Tab::Images => self.images_tab(ui, ctx),
            Tab::Pair => self.pair_tab(ui, ctx),
        });
        self.windows_ui(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devman_core::{Diagnostics, Env, SystemRunner};

    #[test]
    fn renders_every_tab_and_dialog_headless() {
        let dir = std::env::temp_dir().join(format!("devman-gui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let env = Env::for_test(&[("ANDROID_AVD_HOME", dir.to_str().unwrap())], None, None);
        let diag = Diagnostics::detect_for(Some(&dir), &env, false);
        let runner = Arc::new(SystemRunner::default());
        let bridge = Arc::new(SdkBridge::new(diag, dir.join("logs"), runner));
        let mut app = App::new(bridge, Arc::new(SystemRunner::default()), env.with_bundled_sdk(dir.join("sdk")));
        app.setup.open = true;
        app.setup.info = Some((
            Manifest { license_text: "lic".into(), cmdline_tools: installer::Archive { url: "u".into(), size: 1, sha1: "s".into() } },
            None,
        ));
        let ctx = egui::Context::default();
        app.wizard.open = true;
        app.edit = Some(EditState { name: "a".into(), ram: "1".into(), storage: "".into(), gpu: "auto".into() });
        app.dup = Some(("a".into(), "b".into()));
        app.confirm_delete = Some("a".into());
        app.snapshots = Some(("a".into(), vec!["s".into()]));
        app.log_view = Some("a".into());
        for tab in [Tab::Virtual, Tab::Physical, Tab::Images, Tab::Pair] {
            app.tab = tab;
            let _ = ctx.run(egui::RawInput::default(), |ctx| app.frame(ctx));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

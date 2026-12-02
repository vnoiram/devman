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

mod virtual_ui;
mod win;
use win::Win;
use virtual_ui::{err_color, warn_color, EditState, WizardState};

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
    details: Option<String>,
    search: String,
    filter: Option<devman_core::FormFactor>,
    props: std::collections::HashMap<String, devman_core::DeviceProps>,
    props_requested: std::collections::HashSet<String>,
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
            details: None,
            search: String::new(),
            filter: None,
            props: Default::default(),
            props_requested: Default::default(),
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
                Event::Props(serial, p) => {
                    self.props.insert(serial, p);
                }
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
        let wanted: Vec<String> = self
            .physical
            .iter()
            .filter(|d| !d.is_emulator() && d.state == DeviceState::Device && !self.props_requested.contains(&d.serial))
            .map(|d| d.serial.clone())
            .collect();
        for serial in wanted {
            self.props_requested.insert(serial.clone());
            self.send(ctx, Cmd::DeviceProps(serial));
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
        let java_missing = self.java_missing;
        let need_setup = !d.sdk_exists || d.tool(devman_core::sdk::Tool::SdkManager).is_none() || java_missing;

        if need_setup {
            let mut missing = Vec::new();
            if !d.sdk_exists {
                missing.push("Android SDK");
            }
            if d.sdk_exists && d.tool(devman_core::sdk::Tool::SdkManager).is_none() {
                missing.push("Command-line Tools");
            }
            if java_missing {
                missing.push("Java (JDK)");
            }
            egui::Frame::group(ui.style()).inner_margin(egui::Margin::same(14)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.strong("セットアップが必要です");
                        ui.colored_label(warn_color(ui), format!("見つからないもの: {}", missing.join("、")));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("ダウンロードしてセットアップ…").clicked() {
                            self.setup = SetupState { open: true, loading: true, ..Default::default() };
                            self.send(ctx, Cmd::FetchSetupInfo { need_jdk: java_missing });
                        }
                    });
                });
            });
            ui.add_space(12.0);
        }

        let title = if problems.is_empty() && !java_missing { "診断の詳細: 問題なし".to_string() } else { "診断の詳細".to_string() };
        egui::CollapsingHeader::new(title).default_open(false).show(ui, |ui| {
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
                    None => ui.colored_label(err_color(ui), format!("✘ {}: 未検出", t.tool.name())),
                };
            }
            for p in &problems {
                ui.colored_label(warn_color(ui), p);
            }
            if java_missing {
                ui.colored_label(warn_color(ui), "Java が見つかりません（AVD 作成・イメージ導入に必要）");
            }
        });
        ui.add_space(6.0);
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
        Win::new("SDK セットアップ").open(&mut open).default_size([680.0, 560.0]).show(ctx, |ui| {
            let dest = self.sdk_install_dir().map(|p| p.display().to_string()).unwrap_or_default();
            ui.label(format!("インストール先: {dest}（devman のユーザーデータフォルダ）"));
            if self.setup.loading {
                ui.spinner();
                ui.label("ライセンス情報を取得中…");
            }
            if let Some(e) = &self.setup.error {
                ui.colored_label(err_color(ui), format!("エラー: {e}"));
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
        self.device_windows(ctx);

        // Duplicate
        let mut dup_done = false;
        let mut dup_cmd = None;
        if let Some((src, dst)) = &mut self.dup {
            dup_done |= Win::new("AVD を複製").default_size([380.0, 150.0]).show(ctx, |ui| {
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
            let del_closed = Win::new("削除の確認").default_size([380.0, 130.0]).show(ctx, |ui| {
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
            if del_closed {
                self.confirm_delete = None;
            }
        }

        // Snapshots
        let mut close_snap = false;
        if let Some((name, list)) = self.snapshots.clone() {
            close_snap |= Win::new(format!("スナップショット: {name}")).default_size([460.0, 300.0]).show(ctx, |ui| {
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
            Win::new(format!("ログ: {name}")).open(&mut open).default_size([700.0, 420.0]).show(ctx, |ui| {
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
        egui::TopBottomPanel::top("top").frame(egui::Frame::side_top_panel(&ctx.style()).inner_margin(egui::Margin::symmetric(16, 14))).show(ctx, |ui| {
            self.diagnostics_ui(ui, ctx);
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.spacing_mut().button_padding = egui::vec2(18.0, 9.0);
                for (tab, label) in [(Tab::Virtual, "Virtual"), (Tab::Physical, "Physical"), (Tab::Images, "System Images"), (Tab::Pair, "Wi-Fi")] {
                    let selected = self.tab == tab;
                    let v = ui.visuals();
                    let (fill, text) = if selected {
                        (v.selection.bg_fill, v.selection.stroke.color)
                    } else {
                        (v.widgets.inactive.weak_bg_fill, v.text_color())
                    };
                    let rich = egui::RichText::new(label).size(16.0);
                    let rich = if selected { rich.strong().color(text) } else { rich };
                    if ui.add(egui::Button::new(rich).fill(fill).corner_radius(6.0)).clicked() {
                        self.tab = tab;
                    }
                }
            });
            ui.add_space(4.0);
        });
        egui::TopBottomPanel::bottom("status").frame(egui::Frame::side_top_panel(&ctx.style()).inner_margin(egui::Margin::symmetric(16, 10))).show(ctx, |ui| {
            ui.label(&self.status);
        });
        egui::CentralPanel::default().frame(egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::symmetric(16, 14))).show(ctx, |ui| match self.tab {
            Tab::Virtual => self.virtual_tab(ui, ctx),
            Tab::Physical => self.physical_tab(ui, ctx),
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
        let cfg: BTreeMap<String, String> = [("hw.ramSize", "2048"), ("hw.lcd.width", "1080"), ("hw.lcd.height", "2400"), ("abi.type", "x86_64"), ("tag.id", "google_apis_playstore")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let avd = devman_core::Avd::from_parts("a", dir.clone(), &BTreeMap::new(), cfg);
        app.virtuals = vec![
            VirtualDevice { avd: avd.clone(), running_serial: None },
            VirtualDevice { avd, running_serial: Some("emulator-5554".into()) },
        ];
        app.defs = vec![DeviceDefinition { id: "pixel_7".into(), name: "Pixel 7".into(), oem: "Google".into(), tag: String::new() }];
        app.images = vec![SystemImage { package: "system-images;android-34;google_apis;x86_64".into(), api: "34".into(), tag: "google_apis".into(), abi: "x86_64".into(), description: String::new(), installed: true }];
        app.physical = vec![AdbDevice { serial: "R5".into(), state: DeviceState::Device, raw_state: "device".into(), model: Some("SM".into()), product: None, device: None, transport_id: None }];
        app.props.insert("R5".into(), devman_core::DeviceProps { manufacturer: "samsung".into(), model: "SM-G973F".into(), release: "12".into(), sdk: "31".into() });
        app.open_edit("a");
        app.details = Some("a".into());
        app.dup = Some(("a".into(), "b".into()));
        app.confirm_delete = Some("a".into());
        app.snapshots = Some(("a".into(), vec!["s".into()]));
        app.log_view = Some("a".into());
        for step in 0..3 {
            app.wizard.set_step_for_test(step);
            let _ = ctx.run(egui::RawInput::default(), |ctx| app.frame(ctx));
        }
        for tab in [Tab::Virtual, Tab::Physical, Tab::Images, Tab::Pair] {
            app.tab = tab;
            let _ = ctx.run(egui::RawInput::default(), |ctx| app.frame(ctx));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

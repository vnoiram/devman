//! Device Manager style views: virtual device table, physical device table,
//! details/edit dialogs and the "Create Device" wizard.

use super::*;
use super::win::Win;
use devman_core::{api_label, format_size, CommandRunner, FormFactor};

/// Editable `config.ini` fields: (key, label, choices — empty means free text).
const EDIT_FIELDS: &[(&str, &str, &[&str])] = &[
    ("hw.ramSize", "RAM (MB)", &[]),
    ("vm.heapSize", "VM ヒープ (MB)", &[]),
    ("disk.dataPartition.size", "内部ストレージ（例: 6G）", &[]),
    ("sdcard.size", "SD カード（例: 512M）", &[]),
    ("hw.gpu.mode", "グラフィックス", &["auto", "host", "swiftshader_indirect", "angle_indirect", "off"]),
    ("hw.camera.front", "前面カメラ", &["none", "emulated", "webcam0"]),
    ("hw.camera.back", "背面カメラ", &["none", "emulated", "webcam0"]),
    ("hw.initialOrientation", "初期の向き", &["portrait", "landscape"]),
    ("hw.keyboard", "ハードウェアキーボード", &["yes", "no"]),
    ("showDeviceFrame", "デバイスフレーム表示", &["yes", "no"]),
];

pub(super) struct EditField {
    key: &'static str,
    label: &'static str,
    choices: &'static [&'static str],
    value: String,
}

fn fields_from(config: &BTreeMap<String, String>) -> Vec<EditField> {
    EDIT_FIELDS
        .iter()
        .map(|(key, label, choices)| EditField { key, label, choices, value: config.get(*key).cloned().unwrap_or_default() })
        .collect()
}

fn field_grid(ui: &mut egui::Ui, id: &str, fields: &mut [EditField]) {
    egui::Grid::new(id).num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
        for f in fields.iter_mut() {
            ui.label(f.label);
            if f.choices.is_empty() {
                ui.add(egui::TextEdit::singleline(&mut f.value).desired_width(180.0));
            } else {
                egui::ComboBox::from_id_salt((id, f.key)).selected_text(f.value.clone()).show_ui(ui, |ui| {
                    for c in f.choices {
                        ui.selectable_value(&mut f.value, c.to_string(), *c);
                    }
                });
            }
            ui.end_row();
        }
    });
}

fn fields_to_map(fields: &[EditField]) -> BTreeMap<String, String> {
    fields
        .iter()
        .filter(|f| !f.value.trim().is_empty())
        .map(|f| (f.key.to_string(), f.value.trim().to_string()))
        .collect()
}

pub(super) struct EditState {
    name: String,
    fields: Vec<EditField>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ImageTab {
    #[default]
    Recommended,
    X86,
    Other,
}

#[derive(Default)]
pub(super) struct WizardState {
    pub(super) open: bool,
    step: usize,
    category: FormFactor,
    search: String,
    device: Option<usize>,
    image_tab: ImageTab,
    image: Option<String>,
    name: String,
    fields: Vec<EditField>,
}

enum Action {
    Launch(String, LaunchOptions),
    Stop(String),
    Edit(String),
    Duplicate(String),
    Snapshots(String),
    Logs(String),
    Delete(String),
    Details(String),
    ShowOnDisk(std::path::PathBuf),
}

impl WizardState {
    #[cfg(test)]
    pub(super) fn set_step_for_test(&mut self, step: usize) {
        self.open = true;
        self.step = step;
        self.device = Some(0);
        self.image = Some("system-images;android-34;google_apis;x86_64".into());
        if self.fields.is_empty() {
            self.fields = fields_from(&BTreeMap::new());
        }
    }
}

fn host_abi() -> &'static str {
    if cfg!(target_arch = "aarch64") { "arm64-v8a" } else { "x86_64" }
}

/// Theme-aware status colors (plain YELLOW / LIGHT_RED are unreadable on a light background).
pub(super) fn ok_color(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode { egui::Color32::from_rgb(90, 210, 130) } else { egui::Color32::from_rgb(20, 130, 60) }
}
pub(super) fn warn_color(ui: &egui::Ui) -> egui::Color32 {
    ui.visuals().warn_fg_color
}
pub(super) fn err_color(ui: &egui::Ui) -> egui::Color32 {
    ui.visuals().error_fg_color
}

fn status_dot(ui: &mut egui::Ui, running: bool) {
    let (c, tip) = if running { (ok_color(ui), "起動中") } else { (ui.visuals().weak_text_color(), "停止中") };
    ui.colored_label(c, "●").on_hover_text(tip);
}

impl App {
    pub(super) fn open_edit(&mut self, name: &str) {
        if let Some(v) = self.virtuals.iter().find(|v| v.avd.name == name) {
            self.edit = Some(EditState { name: name.to_string(), fields: fields_from(&v.avd.config) });
        }
    }

    pub(super) fn virtual_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            if ui.button("＋ Create Device").clicked() {
                self.wizard = WizardState { open: true, ..Default::default() };
                self.send(ctx, Cmd::LoadWizardData);
            }
            if ui.button("↻").on_hover_text("更新").clicked() {
                self.last_refresh = Instant::now() - REFRESH_EVERY;
            }
            ui.separator();
            ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("🔍 検索").desired_width(160.0));
            egui::ComboBox::from_id_salt("filter")
                .selected_text(self.filter.map(|f| f.label()).unwrap_or("All types"))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.filter, None, "All types");
                    for f in FormFactor::ALL {
                        ui.selectable_value(&mut self.filter, Some(f), f.label());
                    }
                });
        });
        ui.separator();

        let q = self.search.to_lowercase();
        let list: Vec<VirtualDevice> = self
            .virtuals
            .iter()
            .filter(|v| self.filter.is_none_or(|f| v.avd.form_factor == f))
            .filter(|v| q.is_empty() || v.avd.display_name.to_lowercase().contains(&q) || v.avd.name.to_lowercase().contains(&q))
            .cloned()
            .collect();
        if list.is_empty() {
            ui.label(if self.virtuals.is_empty() { "仮想デバイスがありません。「Create Device」から作成できます。" } else { "条件に一致するデバイスがありません。" });
        }
        let mut actions: Vec<Action> = Vec::new();
        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("avds").striped(true).num_columns(7).spacing([18.0, 10.0]).show(ui, |ui| {
                for h in ["", "Device", "Type", "API", "ABI", "Size on Disk", "Actions"] {
                    ui.strong(h);
                }
                ui.end_row();
                for v in &list {
                    let a = &v.avd;
                    let running = v.running_serial.is_some();
                    status_dot(ui, running);
                    ui.vertical(|ui| {
                        ui.strong(&a.display_name);
                        let mut sub = Vec::new();
                        if let Some((w, h)) = a.resolution {
                            sub.push(format!("{w} × {h}"));
                        }
                        if let Some(d) = a.density {
                            sub.push(format!("{d} dpi"));
                        }
                        if let Some(r) = a.ram_mb {
                            sub.push(format!("RAM {r} MB"));
                        }
                        if a.play_store {
                            sub.push("Play Store".into());
                        }
                        if let Some(s) = &v.running_serial {
                            sub.push(s.clone());
                        }
                        ui.small(sub.join(" · "));
                    });
                    ui.label(a.form_factor.label());
                    ui.label(a.api.as_deref().map(api_label).unwrap_or_else(|| "?".into()));
                    ui.label(a.abi.as_deref().unwrap_or("?"));
                    ui.label(format_size(a.disk_size));
                    ui.horizontal(|ui| {
                        match &v.running_serial {
                            Some(s) => {
                                if ui.button("■").on_hover_text("停止").clicked() {
                                    actions.push(Action::Stop(s.clone()));
                                }
                            }
                            None => {
                                if ui.button("▶").on_hover_text("起動").clicked() {
                                    actions.push(Action::Launch(a.name.clone(), LaunchOptions::default()));
                                }
                            }
                        }
                        ui.menu_button("⋮", |ui| {
                            if !running {
                                if ui.button("Cold Boot Now").clicked() {
                                    actions.push(Action::Launch(a.name.clone(), LaunchOptions { cold_boot: true, ..Default::default() }));
                                    ui.close_menu();
                                }
                                if ui.button("Wipe Data").clicked() {
                                    actions.push(Action::Launch(a.name.clone(), LaunchOptions { wipe_data: true, ..Default::default() }));
                                    ui.close_menu();
                                }
                                ui.separator();
                            }
                            if ui.button("Show on Disk").clicked() {
                                actions.push(Action::ShowOnDisk(a.dir.clone()));
                                ui.close_menu();
                            }
                            if ui.button("View Details").clicked() {
                                actions.push(Action::Details(a.name.clone()));
                                ui.close_menu();
                            }
                            if ui.button("Edit").clicked() {
                                actions.push(Action::Edit(a.name.clone()));
                                ui.close_menu();
                            }
                            if ui.button("Duplicate").clicked() {
                                actions.push(Action::Duplicate(a.name.clone()));
                                ui.close_menu();
                            }
                            if ui.button("Snapshots").clicked() {
                                actions.push(Action::Snapshots(a.name.clone()));
                                ui.close_menu();
                            }
                            if ui.button("Logs").clicked() {
                                actions.push(Action::Logs(a.name.clone()));
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("Delete").clicked() {
                                actions.push(Action::Delete(a.name.clone()));
                                ui.close_menu();
                            }
                        });
                    });
                    ui.end_row();
                }
            });
        });
        for act in actions {
            self.apply(ctx, act);
        }
    }

    fn apply(&mut self, ctx: &egui::Context, act: Action) {
        match act {
            Action::Launch(n, o) => self.send(ctx, Cmd::Launch(n, o)),
            Action::Stop(s) => self.send(ctx, Cmd::Stop(s)),
            Action::Edit(n) => self.open_edit(&n),
            Action::Duplicate(n) => self.dup = Some((n.clone(), format!("{n}_copy"))),
            Action::Snapshots(n) => self.send(ctx, Cmd::Snapshots(n)),
            Action::Logs(n) => self.log_view = Some(n),
            Action::Delete(n) => self.confirm_delete = Some(n),
            Action::Details(n) => self.details = Some(n),
            Action::ShowOnDisk(p) => {
                let prog = if cfg!(windows) { "explorer" } else { "xdg-open" };
                if let Err(e) = self.runner.spawn_detached(std::path::Path::new(prog), &[p.display().to_string()], None) {
                    self.status = format!("エラー: フォルダを開けません: {e}");
                }
            }
        }
    }

    pub(super) fn physical_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            if ui.button("📶 Pair devices over Wi-Fi").clicked() {
                self.tab = Tab::Pair;
            }
            if ui.button("↻").on_hover_text("更新").clicked() {
                self.last_refresh = Instant::now() - REFRESH_EVERY;
            }
        });
        ui.separator();
        if let Some(e) = &self.adb_error {
            ui.colored_label(err_color(ui), format!("adb: {e}"));
        }
        let devs: Vec<AdbDevice> = self.physical.iter().filter(|d| !d.is_emulator()).cloned().collect();
        if devs.is_empty() {
            ui.label("接続中の物理デバイスはありません。USB デバッグを有効にして接続するか、Wi-Fi ペアリングを使ってください。");
        }
        let mut disconnect = None;
        egui::Grid::new("phys").striped(true).num_columns(5).spacing([18.0, 10.0]).show(ui, |ui| {
            for h in ["Device", "Serial", "Android", "Status", "Actions"] {
                ui.strong(h);
            }
            ui.end_row();
            for d in &devs {
                let props = self.props.get(&d.serial);
                let name = match props {
                    Some(p) if !p.model.is_empty() => format!("{} {}", p.manufacturer, p.model).trim().to_string(),
                    _ => d.model.clone().unwrap_or_else(|| "-".into()),
                };
                ui.strong(name);
                ui.label(&d.serial);
                ui.label(match props {
                    Some(p) if !p.release.is_empty() => format!("{} (API {})", p.release, p.sdk),
                    _ => "-".into(),
                });
                let (txt, c) = match d.state {
                    DeviceState::Device => ("Online", ok_color(ui)),
                    DeviceState::Unauthorized => ("Unauthorized（端末側で許可）", warn_color(ui)),
                    DeviceState::Offline => ("Offline", err_color(ui)),
                    DeviceState::Other => (d.raw_state.as_str(), ui.visuals().weak_text_color()),
                };
                ui.colored_label(c, txt);
                if d.serial.contains(':') && ui.button("Disconnect").clicked() {
                    disconnect = Some(d.serial.clone());
                }
                ui.end_row();
            }
        });
        if let Some(s) = disconnect {
            self.send(ctx, Cmd::Disconnect(s));
        }
    }

    /// Edit, details and wizard windows.
    pub(super) fn device_windows(&mut self, ctx: &egui::Context) {
        // Edit
        let mut close_edit = false;
        let mut save: Option<Cmd> = None;
        let mut edit_closed = false;
        if let Some(e) = &mut self.edit {
            edit_closed = Win::new(format!("Edit: {}", e.name)).default_size([440.0, 460.0]).show(ctx, |ui| {
                field_grid(ui, "edit", &mut e.fields);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("保存").clicked() {
                        save = Some(Cmd::UpdateConfig(e.name.clone(), fields_to_map(&e.fields)));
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
        if close_edit || edit_closed {
            self.edit = None;
        }

        // Details
        if let Some(name) = self.details.clone() {
            let mut open = true;
            match self.virtuals.iter().find(|v| v.avd.name == name) {
                Some(v) => {
                    let a = v.avd.clone();
                    Win::new(format!("Details: {}", a.display_name)).open(&mut open).default_size([560.0, 520.0]).show(ctx, |ui| {
                        egui::Grid::new("details_summary").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                            let mut row = |k: &str, v: String| {
                                ui.label(k);
                                ui.label(v);
                                ui.end_row();
                            };
                            row("Name", a.name.clone());
                            row("Type", a.form_factor.label().into());
                            row("API", a.api.as_deref().map(api_label).unwrap_or_else(|| "?".into()));
                            row("ABI", a.abi.clone().unwrap_or_default());
                            row("Device", a.device.clone().unwrap_or_default());
                            row("System image tag", a.tag.clone().unwrap_or_default());
                            row("Play Store", if a.play_store { "Yes" } else { "No" }.into());
                            row("Size on disk", format_size(a.disk_size));
                            row("Location", a.dir.display().to_string());
                            row("Status", v.running_serial.clone().unwrap_or_else(|| "停止中".into()));
                        });
                        ui.separator();
                        ui.strong("config.ini");
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            egui::Grid::new("details_cfg").striped(true).num_columns(2).show(ui, |ui| {
                                for (k, val) in &a.config {
                                    ui.monospace(k);
                                    ui.monospace(val);
                                    ui.end_row();
                                }
                            });
                        });
                    });
                }
                None => open = false,
            }
            if !open {
                self.details = None;
            }
        }

        self.wizard_window(ctx);
    }

    fn wizard_window(&mut self, ctx: &egui::Context) {
        if !self.wizard.open {
            return;
        }
        let defs = self.defs.clone();
        let images = self.images.clone();
        let mut install: Option<String> = None;
        let mut create: Option<Cmd> = None;
        let mut close = false;
        let titles = ["1. Select Hardware", "2. System Image", "3. Verify Configuration"];
        let w = &mut self.wizard;
        let wiz_closed = Win::new("Create Device").default_size([760.0, 600.0]).show(ctx, |ui| {
            ui.horizontal(|ui| {
                for (i, t) in titles.iter().enumerate() {
                    if i == w.step {
                        ui.strong(*t);
                    } else {
                        ui.weak(*t);
                    }
                    if i + 1 < titles.len() {
                        ui.label("›");
                    }
                }
            });
            ui.separator();
            match w.step {
                0 => {
                    ui.horizontal(|ui| {
                        for f in FormFactor::ALL {
                            ui.selectable_value(&mut w.category, f, f.label());
                        }
                        ui.separator();
                        ui.add(egui::TextEdit::singleline(&mut w.search).hint_text("🔍 検索").desired_width(140.0));
                    });
                    if defs.is_empty() {
                        ui.label("デバイス定義を読み込み中…（avdmanager が必要です）");
                    }
                    let q = w.search.to_lowercase();
                    egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, false]).show(ui, |ui| {
                        egui::Grid::new("defs").striped(true).num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
                            ui.strong("Name");
                            ui.strong("OEM");
                            ui.end_row();
                            for (i, d) in defs.iter().enumerate() {
                                if d.form_factor() != w.category || (!q.is_empty() && !d.name.to_lowercase().contains(&q)) {
                                    continue;
                                }
                                if ui.selectable_label(w.device == Some(i), &d.name).clicked() {
                                    w.device = Some(i);
                                }
                                ui.label(&d.oem);
                                ui.end_row();
                            }
                        });
                    });
                }
                1 => {
                    let form = w.device.and_then(|i| defs.get(i)).map(|d| d.form_factor()).unwrap_or(FormFactor::Phone);
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut w.image_tab, ImageTab::Recommended, "Recommended");
                        ui.selectable_value(&mut w.image_tab, ImageTab::X86, "x86 Images");
                        ui.selectable_value(&mut w.image_tab, ImageTab::Other, "Other Images");
                    });
                    let mut shown: Vec<&SystemImage> = images
                        .iter()
                        .filter(|i| i.suits(form))
                        .filter(|i| match w.image_tab {
                            ImageTab::Recommended => i.abi == host_abi() && matches!(i.tag.as_str(), "google_apis" | "google_apis_playstore" | "android-tv" | "android-wear"),
                            ImageTab::X86 => i.abi.starts_with("x86"),
                            ImageTab::Other => !i.abi.starts_with("x86"),
                        })
                        .collect();
                    shown.sort_by_key(|i| std::cmp::Reverse(i.api_number()));
                    if images.is_empty() {
                        ui.label("システムイメージ一覧を読み込み中…（sdkmanager と Java が必要です）");
                    }
                    egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, false]).show(ui, |ui| {
                        egui::Grid::new("imgs_wiz").striped(true).num_columns(5).spacing([20.0, 6.0]).show(ui, |ui| {
                            for h in ["Release", "API", "ABI", "Target", ""] {
                                ui.strong(h);
                            }
                            ui.end_row();
                            for i in shown {
                                let release = devman_core::avd::android_version(&i.api).map(|v| format!("Android {v}")).unwrap_or_else(|| i.api.clone());
                                let selected = w.image.as_deref() == Some(i.package.as_str());
                                if i.installed {
                                    if ui.selectable_label(selected, release).clicked() {
                                        w.image = Some(i.package.clone());
                                    }
                                } else {
                                    ui.label(release);
                                }
                                ui.label(&i.api);
                                ui.label(&i.abi);
                                ui.label(i.target_label());
                                if !i.installed && ui.button("⬇ Download").clicked() {
                                    install = Some(i.package.clone());
                                }
                                ui.end_row();
                            }
                        });
                    });
                    if let Some(l) = self.progress.last() {
                        ui.monospace(l);
                    }
                }
                _ => {
                    egui::Grid::new("verify").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                        ui.label("AVD Name");
                        ui.add(egui::TextEdit::singleline(&mut w.name).desired_width(220.0));
                        ui.end_row();
                        ui.label("Hardware");
                        ui.label(w.device.and_then(|i| defs.get(i)).map(|d| d.name.as_str()).unwrap_or("-"));
                        ui.end_row();
                        ui.label("System Image");
                        ui.label(w.image.as_deref().unwrap_or("-"));
                        ui.end_row();
                    });
                    ui.separator();
                    ui.strong("Advanced Settings");
                    field_grid(ui, "wiz_fields", &mut w.fields);
                    ui.label("AVD 名に使える文字: 英数字 . _ -");
                }
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("キャンセル").clicked() {
                    close = true;
                }
                if w.step > 0 && ui.button("Previous").clicked() {
                    w.step -= 1;
                }
                let ready = match w.step {
                    0 => w.device.is_some(),
                    1 => w.image.is_some(),
                    _ => !w.name.trim().is_empty(),
                };
                let last = w.step == 2;
                if ui.add_enabled(ready, egui::Button::new(if last { "Finish" } else { "Next" })).clicked() {
                    if last {
                        create = Some(Cmd::CreateAvd {
                            name: w.name.trim().to_string(),
                            image: w.image.clone().unwrap_or_default(),
                            device: w.device.and_then(|i| defs.get(i)).map(|d| d.id.clone()).unwrap_or_default(),
                            extra: fields_to_map(&w.fields),
                        });
                        close = true;
                    } else {
                        w.step += 1;
                        if w.step == 1 {
                            w.image = None;
                        }
                        if w.step == 2 {
                            let dev = w.device.and_then(|i| defs.get(i));
                            let api = w.image.as_deref().and_then(|p| p.split(';').nth(1)).unwrap_or("").trim_start_matches("android-").to_string();
                            if w.name.is_empty() {
                                let base = dev.map(|d| d.id.clone()).unwrap_or_else(|| "device".into());
                                w.name = format!("{base}_API_{api}");
                            }
                            if w.fields.is_empty() {
                                w.fields = fields_from(&BTreeMap::new());
                            }
                        }
                    }
                }
            });
        });
        if wiz_closed {
            close = true;
        }
        if let Some(p) = install {
            self.progress.clear();
            self.send(ctx, Cmd::InstallImage(p));
        }
        if let Some(c) = create {
            self.send(ctx, c);
        }
        if close {
            self.wizard.open = false;
        }
    }
}

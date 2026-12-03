//! Main-window parts for the other backends (QEMU, containers) and the guest
//! features (APK, feature panel, ARM check, Bluetooth bridge).

use super::*;
use crate::ext::{FeatureOp, NewContainer};
use crate::filepick;
use devman_core::btbridge::{self, Dongle};
use devman_core::container::{self, ContainerRepo};
use devman_core::profile::Bluetooth;
use devman_core::qemu::{self, Arch, Disk, HostCaps};
use devman_core::sdk::Tool;
use slint::Model;

// ------------------------------------------------------------- availability

/// What each backend needs on this host (for the wizard's cards).
pub(super) struct Avail {
    avd: Availability,
    qemu: Availability,
    ctr: Availability,
}

impl Avail {
    pub(super) fn of(s: &State) -> Self {
        let d = &s.bridge.diag;
        let avd = if d.sdk_exists && d.tool(Tool::Emulator).is_some() {
            Availability::Ready
        } else {
            Availability::NeedsSetup(vec!["Android SDK をセットアップしてください".into()])
        };
        Self {
            avd,
            qemu: s.avail_qemu.clone(),
            ctr: s.avail_ctr.clone(),
        }
    }

    fn get(&self, b: Backend) -> &Availability {
        match b {
            Backend::AndroidEmulator => &self.avd,
            Backend::Qemu => &self.qemu,
            Backend::Container => &self.ctr,
        }
    }

    /// AVD: always (the wizard explains what is missing). Others: only when ready.
    pub(super) fn usable(&self, b: Backend) -> bool {
        match b {
            Backend::AndroidEmulator => true,
            _ => self.get(b).is_ready(),
        }
    }
}

pub(super) fn backend_usable(s: &State, b: Backend) -> bool {
    Avail::of(s).usable(b)
}

pub(super) fn cards(avail: &Avail) -> Vec<MethodCard> {
    Backend::ALL
        .iter()
        .map(|&b| {
            let (title, tag, desc) = match b {
                Backend::AndroidEmulator => (
                    "Android Emulator",
                    "推奨",
                    "Android SDK のエミュレーター。Google Play、カメラ、マイク、位置情報、センサー、Bluetooth（USB ドングル）など OS との連携が最も充実しています。x86_64 の Google APIs / Google Play イメージなら ARM のアプリも変換で動きます。",
                ),
                Backend::Qemu => (
                    "QEMU 直接",
                    "実験的",
                    "自分で用意したゲスト（Android-x86 系、arm64 のイメージなど）を QEMU で直接起動します。arm64 のゲストは x86_64 のホストではソフトウェアで動くため低速です。OS との連携はほとんどありません。",
                ),
                Backend::Container => (
                    "コンテナ",
                    "実験的",
                    "Redroid（Android 16）を WSL2 の Docker で動かします。起動が速く軽量です。ARM 変換は SDK のイメージから PC 内で合成します。Bluetooth と Google Play は使えません。",
                ),
            };
            let a = avail.get(b);
            MethodCard {
                title: ss(title),
                badge: ss(b.badge()),
                tag: ss(tag),
                desc: ss(desc),
                status: if b == Backend::AndroidEmulator && !a.is_ready() {
                    1
                } else {
                    a.code()
                },
                status_text: ss(a.text()),
            }
        })
        .collect()
}

pub(super) fn valid_distro(d: &str) -> bool {
    d.is_empty()
        || (d.len() <= 64
            && !d.starts_with('-')
            && d.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
}

// --------------------------------------------------------------------- rows

fn ctr_arm(st: &State, c: &ContainerVm) -> ArmSupport {
    st.ctr_arm
        .get(&c.name)
        .cloned()
        .unwrap_or(if c.translation {
            ArmSupport::LikelyTranslated
        } else {
            ArmSupport::None
        })
}

/// QEMU VMs and containers as rows, with whether they run arm64 apps.
pub(super) fn other_rows(st: &State) -> Vec<(VmRow, bool)> {
    let host = HostCaps::detect(st.accel);
    let mut rows = Vec::new();
    for (vm, running) in &st.qemu {
        let mut sub = vec![
            qemu::accel_label(vm, &host).to_string(),
            format!("{} vCPU", vm.cpus),
            format!("{} MB", vm.memory_mb),
        ];
        if let Some(p) = vm.adb_port {
            sub.push(format!("adb 127.0.0.1:{p}"));
        }
        if let Disk::External(p) = &vm.disk {
            sub.push(format!("ディスク: {}", p.display()));
        }
        let arm = vm.arm_support();
        rows.push((
            VmRow {
                key: ss(row_key(Backend::Qemu, &vm.name)),
                name: ss(&vm.name),
                title: ss(&vm.name),
                subtitle: ss(sub.join(" · ")),
                kind: ss("—"),
                api: ss("—"),
                abi: ss(vm.arch.key()),
                size: ss(std::fs::metadata(vm.disk_path())
                    .map(|m| format_size(m.len()))
                    .unwrap_or_else(|_| "—".into())),
                running: *running,
                backend: Backend::Qemu.index(),
                arm: arm.code(),
                arm_label: ss(arm.badge()),
                accel: ss(qemu::accel_label(vm, &host)),
            },
            arm.runs_arm64(),
        ));
    }
    for (c, running) in &st.containers {
        let mut sub = vec![
            format!("{} × {}", c.width, c.height),
            format!("{} dpi", c.dpi),
            c.serial(),
            format!("WSL2 {}", c.distro),
            "ソフトウェア描画".into(),
        ];
        if running.is_none() {
            sub.push("状態不明".into());
        }
        let arm = ctr_arm(st, c);
        rows.push((
            VmRow {
                key: ss(row_key(Backend::Container, &c.name)),
                name: ss(&c.name),
                title: ss(&c.name),
                subtitle: ss(sub.join(" · ")),
                kind: ss(FormFactor::Phone.label()),
                api: ss("API 36 · Android 16"),
                abi: ss("x86_64"),
                size: ss("—"),
                running: *running == Some(true),
                backend: Backend::Container.index(),
                arm: arm.code(),
                arm_label: ss(arm.badge()),
                accel: ss(""),
            },
            arm.runs_arm64(),
        ));
    }
    rows
}

/// adb serials of QEMU VMs and containers (not physical devices).
pub(super) fn own_serials(st: &State) -> HashSet<String> {
    let ports = st
        .qemu
        .iter()
        .filter_map(|(v, _)| v.adb_port)
        .chain(st.containers.iter().map(|(c, _)| c.port));
    ports
        .flat_map(|p| [format!("127.0.0.1:{p}"), format!("localhost:{p}")])
        .collect()
}

/// Stop the Bluetooth bridge of AVDs that were running and are gone now.
/// A bridge whose AVD has not appeared yet (still starting) is kept.
pub(super) fn stop_finished_bridges(s: &mut State, virtuals: &[VirtualDevice]) {
    let running: HashSet<&str> = virtuals
        .iter()
        .filter(|v| v.running_serial.is_some())
        .map(|v| v.avd.name.as_str())
        .collect();
    let bt = s.bt.clone();
    // Never wait on the UI thread: a bridge may be starting right now.
    let Ok(mut bt) = bt.try_lock() else { return };
    for avd in bt.avds() {
        if running.contains(avd.as_str()) {
            s.bt_seen.insert(avd);
        } else if s.bt_seen.remove(&avd) {
            bt.stop(&avd);
        }
    }
}

// ------------------------------------------------------------------ actions

fn find_qemu<'a>(s: &'a State, name: &str) -> Option<&'a QemuVm> {
    s.qemu.iter().map(|(v, _)| v).find(|v| v.name == name)
}

fn find_ctr<'a>(s: &'a State, name: &str) -> Option<(&'a ContainerVm, Option<bool>)> {
    s.containers
        .iter()
        .find(|(c, _)| c.name == name)
        .map(|(c, r)| (c, *r))
}

/// adb serial of a running Android guest.
fn serial_of(s: &State, key: &VmKey) -> Option<String> {
    match key.backend {
        Backend::AndroidEmulator => s.avd(&key.name).and_then(|v| v.running_serial.clone()),
        Backend::Container => find_ctr(s, &key.name)
            .filter(|(_, r)| *r == Some(true))
            .map(|(c, _)| c.serial()),
        Backend::Qemu => None,
    }
}

pub(super) fn launch_other(st: &Shared, key: &VmKey, mode: i32) {
    let mut s = st.borrow_mut();
    match key.backend {
        Backend::Qemu => s.send_ext(ExtCmd::QemuStart {
            name: key.name.clone(),
            from_iso: mode == 3,
        }),
        Backend::Container => {
            let gen = s.arm_generation(key);
            s.send_ext(ExtCmd::CtrStart {
                name: key.name.clone(),
                gen,
            })
        }
        Backend::AndroidEmulator => {}
    }
}

pub(super) fn halt_other(s: &State, key: &VmKey) {
    match key.backend {
        Backend::Qemu => s.send_ext(ExtCmd::QemuStop {
            name: key.name.clone(),
            force: false,
        }),
        Backend::Container => s.send_ext(ExtCmd::CtrStop(key.name.clone())),
        Backend::AndroidEmulator => {}
    }
}

fn open_folder(ui: &MainWindow, st: &Shared, dir: &Path) {
    use devman_core::CommandRunner;
    let r = devman_core::syspath::folder_opener().and_then(|prog| {
        st.borrow()
            .runner
            .spawn_detached(&prog, &[dir.display().to_string()], None)
    });
    if let Err(e) = r {
        set_status(ui, format!("エラー: フォルダを開けません: {e}"));
    }
}

fn show_details(
    st: &Shared,
    key: &VmKey,
    arm: &ArmSupport,
    summary: Vec<(&str, String)>,
    config: String,
) {
    let win = DetailsDialog::new().expect("dialog");
    win.set_heading(ss(format!("Details: {}", key.name)));
    win.set_backend(key.backend.index());
    win.set_arm(arm.code());
    win.set_arm_label(ss(arm.badge()));
    win.set_config_title(ss("定義（JSON）"));
    win.set_summary(model(
        summary
            .into_iter()
            .map(|(k, v)| KV { k: ss(k), v: ss(v) })
            .collect(),
    ));
    win.set_config(model(
        config
            .lines()
            .map(|l| KV {
                k: ss(l),
                v: ss(""),
            })
            .collect(),
    ));
    win.on_dismiss({
        let st = st.clone();
        move || {
            if let Some(w) = st.borrow_mut().details.take() {
                let _ = w.hide();
            }
        }
    });
    let _ = win.show();
    st.borrow_mut().details = Some(win);
}

fn show_text(st: &Shared, heading: String, text: String, reload: impl Fn() + 'static) {
    let win = LogDialog::new().expect("dialog");
    win.set_heading(ss(heading));
    win.set_text(ss(text));
    win.on_reload(reload);
    win.on_dismiss({
        let st = st.clone();
        move || {
            if let Some(c) = st.borrow_mut().log.take() {
                let _ = c.win.hide();
            }
        }
    });
    let _ = win.show();
    st.borrow_mut().log = Some(LogCtx { win });
}

/// Edit dialog for QEMU / container settings; `make` turns the values into a command.
fn open_form_edit(
    ui: &MainWindow,
    st: &Shared,
    name: &str,
    fields: Vec<EditField>,
    make: impl Fn(&BTreeMap<String, String>) -> Result<ExtCmd, String> + 'static,
) {
    let win = EditDialog::new().expect("dialog");
    win.set_heading(ss(format!("Edit: {name}")));
    win.set_fields(fields_model(&fields));
    win.on_field_edited({
        let st = st.clone();
        move |i, v| {
            if let Some(e) = &mut st.borrow_mut().edit {
                if let Some(f) = e.fields.get_mut(i as usize) {
                    f.value = v.to_string();
                }
            }
        }
    });
    win.on_save({
        let (st, weak) = (st.clone(), ui.as_weak());
        move || {
            let values: BTreeMap<String, String> = match &st.borrow().edit {
                Some(e) => e
                    .fields
                    .iter()
                    .map(|f| (f.key.to_string(), f.value.clone()))
                    .collect(),
                None => return,
            };
            match make(&values) {
                Ok(cmd) => {
                    st.borrow().send_ext(cmd);
                    if let Some(e) = st.borrow_mut().edit.take() {
                        let _ = e.win.hide();
                    }
                }
                Err(msg) => {
                    if let Some(ui) = weak.upgrade() {
                        set_status(&ui, format!("エラー: {msg}"));
                    }
                    if let Some(e) = &st.borrow().edit {
                        e.win.set_heading(ss(format!("Edit: {} — {msg}", e.name)));
                    }
                }
            }
        }
    });
    win.on_cancel({
        let st = st.clone();
        move || {
            if let Some(e) = st.borrow_mut().edit.take() {
                let _ = e.win.hide();
            }
        }
    });
    let _ = win.show();
    st.borrow_mut().edit = Some(EditCtx {
        win,
        name: name.to_string(),
        fields,
    });
}

fn tail(path: &Path, n: usize) -> String {
    match std::fs::read_to_string(path) {
        Ok(t) => {
            let lines: Vec<&str> = t.lines().collect();
            lines[lines.len().saturating_sub(n)..].join("\n")
        }
        Err(_) => "（ログがありません）".into(),
    }
}

pub(super) fn more_other(ui: &MainWindow, st: &Shared, key: &VmKey, action: &str) {
    let name = key.name.clone();
    match (key.backend, action) {
        (Backend::Qemu, "force-stop") => {
            st.borrow().send_ext(ExtCmd::QemuStop { name, force: true })
        }
        (Backend::Qemu, "disk") => {
            let dir = find_qemu(&st.borrow(), &name).map(|v| v.dir.clone());
            if let Some(d) = dir {
                open_folder(ui, st, &d);
            }
        }
        (Backend::Qemu, "details") => {
            let Some(vm) = find_qemu(&st.borrow(), &name).cloned() else {
                return;
            };
            let running = st.borrow().qemu.iter().any(|(v, r)| v.name == name && *r);
            show_details(
                st,
                key,
                &vm.arm_support(),
                vec![
                    ("方式", "QEMU 直接".into()),
                    ("アーキテクチャ", vm.arch.key().into()),
                    ("メモリ", format!("{} MB", vm.memory_mb)),
                    ("CPU", vm.cpus.to_string()),
                    ("ディスク", vm.disk_path().display().to_string()),
                    (
                        "ISO",
                        vm.iso
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "—".into()),
                    ),
                    (
                        "adb",
                        vm.adb_port
                            .map(|p| format!("127.0.0.1:{p}"))
                            .unwrap_or_else(|| "転送なし".into()),
                    ),
                    ("ARM アプリ", vm.arm_support().describe()),
                    ("フォルダ", vm.dir.display().to_string()),
                    ("状態", if running { "実行中" } else { "停止中" }.into()),
                ],
                vm.to_json(),
            );
        }
        (Backend::Qemu, "logs") => {
            let Some(path) = find_qemu(&st.borrow(), &name).map(|v| v.log_path()) else {
                return;
            };
            let weak_st = st.clone();
            let p2 = path.clone();
            show_text(st, format!("Logs: {name}"), tail(&path, 300), move || {
                if let Some(c) = &weak_st.borrow().log {
                    c.win.set_text(ss(tail(&p2, 300)));
                }
            });
        }
        (Backend::Qemu, "delete") => {
            let external =
                find_qemu(&st.borrow(), &name).is_some_and(|v| matches!(v.disk, Disk::External(_)));
            let st2 = st.clone();
            let n = name.clone();
            show_prompt(
                st,
                "削除の確認",
                &if external {
                    format!("{name} の設定と UEFI の変数を削除します。参照している既存のディスクは削除しません。")
                } else {
                    format!("{name} をディスクごと削除します。元に戻せません。")
                },
                None,
                "削除",
                true,
                move |_| st2.borrow().send_ext(ExtCmd::QemuDelete(n.clone())),
            );
        }
        (Backend::Qemu, "edit") => {
            let Some(vm) = find_qemu(&st.borrow(), &name).cloned() else {
                return;
            };
            let fields = vec![
                field("memory", "メモリ (MB)", &[], vm.memory_mb.to_string()),
                field("cpus", "CPU 数", &[], vm.cpus.to_string()),
                field(
                    "iso",
                    "インストール用 ISO（空欄でなし）",
                    &[],
                    vm.iso
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                ),
                field(
                    "adb_port",
                    "adb の転送ポート（空欄で転送なし）",
                    &[],
                    vm.adb_port.map(|p| p.to_string()).unwrap_or_default(),
                ),
            ];
            open_form_edit(ui, st, &name, fields, move |f| {
                let get = |k: &str| f.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
                let parse = |k: &str, lo: u32, hi: u32, label: &str| {
                    get(k)
                        .parse::<u32>()
                        .ok()
                        .filter(|v| (lo..=hi).contains(v))
                        .ok_or(format!("{label} は {lo}〜{hi} で入力してください"))
                };
                let iso = match get("iso") {
                    s if s.is_empty() => None,
                    s => {
                        let p = PathBuf::from(&s);
                        if !(p.is_absolute() && p.is_file()) {
                            return Err("ISO が見つかりません（絶対パスで指定してください）".into());
                        }
                        Some(p)
                    }
                };
                let adb_port = match get("adb_port") {
                    s if s.is_empty() => None,
                    _ => Some(parse("adb_port", 1024, 65535, "adb のポート")? as u16),
                };
                Ok(ExtCmd::QemuUpdate(QemuVm {
                    memory_mb: parse("memory", 512, 262_144, "メモリ")?,
                    cpus: parse("cpus", 1, 64, "CPU 数")?,
                    iso,
                    adb_port,
                    ..vm.clone()
                }))
            });
        }
        (Backend::Qemu, "duplicate") => {
            let st2 = st.clone();
            let src = name.clone();
            show_prompt(
                st,
                "VM を複製",
                &format!("複製元: {name}（停止中であること。ディスクも複製します）\n新しい名前（英数字 _ -）"),
                Some(&format!("{name}-copy")),
                "複製",
                false,
                move |dst| {
                    st2.borrow()
                        .send_ext(ExtCmd::QemuDuplicate(src.clone(), dst.trim().to_string()))
                },
            );
        }
        (Backend::Container, "edit") => {
            let Some(c) = find_ctr(&st.borrow(), &name).map(|(c, _)| c.clone()) else {
                return;
            };
            let fields = vec![
                field("width", "画面の幅", &[], c.width.to_string()),
                field("height", "画面の高さ", &[], c.height.to_string()),
                field("dpi", "DPI", &[], c.dpi.to_string()),
                field(
                    "memory",
                    "メモリ上限 (MB、0 で無制限)",
                    &[],
                    c.memory_mb.to_string(),
                ),
            ];
            open_form_edit(ui, st, &name, fields, move |f| {
                let parse = |k: &str, lo: u32, hi: u32, label: &str| {
                    f.get(k)
                        .and_then(|v| v.trim().parse::<u32>().ok())
                        .filter(|v| (lo..=hi).contains(v))
                        .ok_or(format!("{label} は {lo}〜{hi} で入力してください"))
                };
                Ok(ExtCmd::CtrEdit {
                    name: c.name.clone(),
                    width: parse("width", 320, 4096, "幅")?,
                    height: parse("height", 320, 4096, "高さ")?,
                    dpi: parse("dpi", 120, 640, "DPI")?,
                    memory_mb: parse("memory", 0, 262_144, "メモリ上限")?,
                })
            });
        }
        (Backend::Container, "screen") => st.borrow().send_ext(ExtCmd::CtrScreen(name)),
        (Backend::Container, "apk" | "features" | "verify-arm") => {
            guest_action(ui, st, key, action)
        }
        (Backend::Container, "details") => {
            let Some((c, running)) = find_ctr(&st.borrow(), &name).map(|(c, r)| (c.clone(), r))
            else {
                return;
            };
            let arm = ctr_arm(&st.borrow(), &c);
            show_details(
                st,
                key,
                &arm,
                vec![
                    ("方式", "コンテナ（Redroid on WSL2 + Docker）".into()),
                    ("イメージ", c.image.clone()),
                    (
                        "コンテナ / ボリューム",
                        format!("{} / {}", c.container(), c.volume()),
                    ),
                    ("管理 ID", c.id.clone()),
                    ("WSL", c.distro.clone()),
                    ("adb", c.serial()),
                    (
                        "画面",
                        format!("{} × {} · {} dpi", c.width, c.height, c.dpi),
                    ),
                    (
                        "メモリ上限",
                        if c.memory_mb == 0 {
                            "なし".into()
                        } else {
                            format!("{} MB", c.memory_mb)
                        },
                    ),
                    ("ARM アプリ", arm.describe()),
                    ("binfmt_misc", if c.binfmt { "有効" } else { "無効" }.into()),
                    ("データのサイズ", "取得中…".into()),
                    (
                        "状態",
                        match running {
                            Some(true) => "実行中",
                            Some(false) => "停止中",
                            None => "不明",
                        }
                        .into(),
                    ),
                ],
                c.to_json(),
            );
            st.borrow().send_ext(ExtCmd::CtrSize(name));
        }
        (Backend::Container, "logs") => {
            let st2 = st.clone();
            let n = name.clone();
            show_text(
                st,
                format!("Logs: {name}"),
                "読み込み中…".into(),
                move || st2.borrow().send_ext(ExtCmd::CtrLogs(n.clone())),
            );
            st.borrow().send_ext(ExtCmd::CtrLogs(name));
        }
        (Backend::Container, "wipe") => {
            let st2 = st.clone();
            let n = name.clone();
            show_prompt(
                st,
                "データの初期化",
                &format!("{name} のデータ（アプリと設定）をすべて消去し、作成直後の状態に戻します。元に戻せません。"),
                None,
                "初期化",
                true,
                move |_| st2.borrow().send_ext(ExtCmd::CtrWipe(n.clone())),
            );
        }
        (Backend::Container, "delete") => {
            let st2 = st.clone();
            let n = name.clone();
            show_prompt(
                st,
                "削除の確認",
                &format!(
                    "{name} のコンテナを削除します。\nデータ（ボリューム devman-{name}-data）も削除する場合は、下の欄に「データも削除」と入力してください。空欄ならデータは残します。"
                ),
                Some(""),
                "削除",
                true,
                move |text| {
                    st2.borrow().send_ext(ExtCmd::CtrDelete {
                        name: n.clone(),
                        with_data: text.trim() == "データも削除",
                    })
                },
            );
        }
        _ => {}
    }
}

/// Actions on a running Android guest (AVD or container).
pub(super) fn guest_action(ui: &MainWindow, st: &Shared, key: &VmKey, action: &str) {
    let serial = serial_of(&st.borrow(), key);
    match action {
        "features" => open_features(st, key),
        "bluetooth" => open_bluetooth(st, &key.name),
        "verify-arm" => {
            let Some(serial) = serial else {
                set_status(ui, "起動してから確認してください");
                return;
            };
            let mut s = st.borrow_mut();
            let gen = s.arm_generation(key);
            s.send_ext(ExtCmd::VerifyArm {
                key: key.clone(),
                serial,
                gen,
            });
            drop(s);
            set_status(ui, format!("{}: ARM 対応を確認しています…", key.name));
        }
        "apk" => {
            let Some(serial) = serial else {
                set_status(ui, "起動してからインストールしてください");
                return;
            };
            if filepick::available() {
                if let Some(path) = filepick::open_file(
                    "インストールするアプリ",
                    &[
                        (
                            "Android パッケージ (*.apk;*.apks;*.xapk;*.apkm)",
                            "*.apk;*.apks;*.xapk;*.apkm",
                        ),
                        ("すべてのファイル", "*.*"),
                    ],
                ) {
                    st.borrow().send_ext(ExtCmd::InstallApk {
                        serial,
                        path,
                        force: false,
                    });
                    set_status(ui, "APK を確認しています…");
                }
            } else {
                let st2 = st.clone();
                show_prompt(
                    st,
                    "APK をインストール",
                    "APK / APKS / XAPK / APKM ファイルのパス",
                    Some(""),
                    "インストール",
                    false,
                    move |p| {
                        let path = PathBuf::from(p.trim());
                        if path.is_absolute() {
                            st2.borrow().send_ext(ExtCmd::InstallApk {
                                serial: serial.clone(),
                                path,
                                force: false,
                            });
                        }
                    },
                );
            }
        }
        _ => {}
    }
}

// ----------------------------------------------------------- feature panel

/// Keep the feature panel's "running" state in step with the device.
pub(super) fn sync_features(s: &State) {
    if let Some(f) = &s.features {
        f.win.set_running(serial_of(s, &f.key).is_some());
    }
}

const AVD_CAPS: &str = "位置情報・画面の向き・SMS・カメラ（Web カメラ）・マイク・ファイル送信: ○\nBluetooth: ○（USB ドングルと Bumble。行のメニューの「Bluetooth…」から設定）\nGoogle Play / FCM: Google Play イメージで ○\nGPU: ホストの GPU（失敗するときはソフトウェア描画）";
const CTR_CAPS: &str = "arm64 アプリ: △（変換を PC 内で合成。対象アプリの動作は実際に確認してください）\nGoogle Play / FCM: ✕（GApps は含みません）\nBluetooth: ✕（Redroid に Bluetooth の HAL がありません）\nカメラ・マイク: ✕ / △（未検証）\n位置情報・センサー: △（モック位置情報のアプリなどで代用）\nネットワーク: ○（WSL2 の NAT 経由）\n画面・入力・クリップボード: ○（scrcpy）\nGPU: △（ソフトウェア描画。重い 3D は遅い）\n使えない機能を求めるアプリには Android Emulator（AVD）を使ってください。";

fn open_features(st: &Shared, key: &VmKey) {
    let win = FeaturesDialog::new().expect("dialog");
    let (running, mic) = {
        let s = st.borrow();
        let mic = (key.backend == Backend::AndroidEmulator)
            && s.bridge
                .load_profile(&key.name)
                .map(|p| p.feature_bool("host_audio"))
                .unwrap_or(false);
        (serial_of(&s, key).is_some(), mic)
    };
    win.set_heading(ss(format!("機能パネル: {}", key.name)));
    win.set_backend(key.backend.index());
    win.set_running(running);
    win.set_mic(mic);
    win.set_capabilities(ss(match key.backend {
        Backend::Container => CTR_CAPS,
        _ => AVD_CAPS,
    }));
    let op = {
        let (st, key) = (st.clone(), key.clone());
        move |op: FeatureOp| {
            let s = st.borrow();
            match serial_of(&s, &key) {
                Some(serial) => s.send_ext(ExtCmd::Feature { serial, op }),
                None => {
                    if let Some(f) = &s.features {
                        f.win.set_status(ss("起動中のデバイスがありません"));
                        f.win.set_status_error(true);
                    }
                }
            }
        }
    };
    let status = |w: &FeaturesDialog, msg: &str| {
        w.set_status(ss(msg));
        w.set_status_error(true);
    };
    win.on_send_geo({
        let (op, weak) = (op.clone(), win.as_weak());
        move || {
            let Some(w) = weak.upgrade() else { return };
            match (
                w.get_lat().trim().parse::<f64>(),
                w.get_lon().trim().parse::<f64>(),
            ) {
                (Ok(lat), Ok(lon)) => op(FeatureOp::Geo(lat, lon)),
                _ => status(&w, "緯度・経度を数値で入力してください"),
            }
        }
    });
    win.on_rotate({
        let op = op.clone();
        move |l| op(FeatureOp::Rotate(l))
    });
    win.on_send_sms({
        let (op, weak) = (op.clone(), win.as_weak());
        move || {
            if let Some(w) = weak.upgrade() {
                op(FeatureOp::Sms(
                    w.get_sms_from().trim().to_string(),
                    w.get_sms_text().to_string(),
                ))
            }
        }
    });
    win.on_pick_file({
        let weak = win.as_weak();
        move || {
            let Some(w) = weak.upgrade() else { return };
            if !filepick::available() {
                status(&w, "ファイルのパスを入力してください");
            } else if let Some(p) =
                filepick::open_file("送るファイル", &[("すべてのファイル", "*.*")])
            {
                w.set_push_path(ss(p.display().to_string()));
            }
        }
    });
    win.on_push({
        let (op, weak) = (op.clone(), win.as_weak());
        move || {
            let Some(w) = weak.upgrade() else { return };
            let p = PathBuf::from(w.get_push_path().trim());
            if p.is_absolute() && p.is_file() {
                op(FeatureOp::Push(p));
            } else {
                status(&w, "ファイルが見つかりません（絶対パスで指定してください）");
            }
        }
    });
    win.on_list_webcams({
        let st = st.clone();
        move || st.borrow().send_ext(ExtCmd::Webcams)
    });
    win.on_apply_webcam({
        let (st, name, weak) = (st.clone(), key.name.clone(), win.as_weak());
        move || {
            let Some(w) = weak.upgrade() else { return };
            let cam = w.get_webcam().to_string();
            if cam.starts_with("webcam") {
                st.borrow().send(Cmd::UpdateConfig(
                    name.clone(),
                    [("hw.camera.back".to_string(), cam)].into_iter().collect(),
                ));
            }
        }
    });
    win.on_mic_toggled({
        let (st, name, weak) = (st.clone(), key.name.clone(), win.as_weak());
        move |on| {
            let s = st.borrow();
            let r = s.bridge.load_profile(&name).and_then(|mut p| {
                p.set_feature_bool("host_audio", on);
                s.bridge.save_profile(&name, &p)
            });
            if let (Err(e), Some(w)) = (r, weak.upgrade()) {
                status(&w, &format!("保存できません: {e}"));
            }
        }
    });
    win.on_dismiss({
        let st = st.clone();
        move || {
            if let Some(f) = st.borrow_mut().features.take() {
                let _ = f.win.hide();
            }
        }
    });
    let _ = win.show();
    st.borrow_mut().features = Some(FeatCtx {
        win,
        key: key.clone(),
    });
}

// ---------------------------------------------------------------- bluetooth

fn open_bluetooth(st: &Shared, avd: &str) {
    let win = BluetoothDialog::new().expect("dialog");
    let profile = st.borrow().bridge.load_profile(avd).unwrap_or_default();
    win.set_heading(ss(format!("Bluetooth: {avd}")));
    win.set_license(ss(btbridge::BUMBLE_LICENSE));
    win.set_help(ss(btbridge::DRIVER_HELP));
    win.set_python(ss("確認中…"));
    win.set_enabled(profile.bluetooth.enabled);
    let saved = profile
        .bluetooth
        .usb_index
        .or(st.borrow().settings.bt_usb_index);
    let dongles: Vec<Dongle> = saved
        .map(|i| Dongle {
            index: i,
            id: String::new(),
            name: "（保存済み）".into(),
        })
        .into_iter()
        .collect();
    win.set_dongles(model(dongles.iter().map(|d| ss(d.label())).collect()));
    win.set_dongle_index(if dongles.is_empty() { -1 } else { 0 });
    win.on_install({
        let (st, weak) = (st.clone(), win.as_weak());
        move || {
            if let Some(w) = weak.upgrade() {
                if !w.get_consent() {
                    return;
                }
                w.set_installing(true);
                w.set_log(ss(""));
            }
            if let Some(b) = &mut st.borrow_mut().bt_win {
                b.log.clear();
            }
            st.borrow().send_ext(ExtCmd::BtInstall);
        }
    });
    win.on_detect({
        let st = st.clone();
        move || st.borrow().send_ext(ExtCmd::BtDongles)
    });
    win.on_save({
        let st = st.clone();
        move || {
            let mut s = st.borrow_mut();
            let Some(b) = &s.bt_win else { return };
            let (w, avd) = (b.win.clone_strong(), b.avd.clone());
            let usb = usize::try_from(w.get_dongle_index())
                .ok()
                .and_then(|i| b.dongles.get(i))
                .map(|d| d.index);
            let enabled = w.get_enabled();
            if enabled && usb.is_none() {
                w.set_error(ss("ドングルを検出して選んでください"));
                return;
            }
            let r = s.bridge.load_profile(&avd).and_then(|mut p| {
                p.bluetooth = Bluetooth {
                    enabled,
                    usb_index: usb,
                };
                s.bridge.save_profile(&avd, &p)
            });
            if let Err(e) = r {
                w.set_error(ss(format!("保存できません: {e}")));
                return;
            }
            if usb.is_some() && s.settings.bt_usb_index != usb {
                s.settings.bt_usb_index = usb;
                if let Some(p) = &s.settings_path {
                    let _ = s.settings.save(p);
                }
            }
            let _ = w.hide();
            s.bt_win = None;
        }
    });
    win.on_dismiss({
        let st = st.clone();
        move || {
            if let Some(b) = st.borrow_mut().bt_win.take() {
                let _ = b.win.hide();
            }
        }
    });
    let _ = win.show();
    st.borrow_mut().bt_win = Some(BtCtx {
        win,
        avd: avd.to_string(),
        dongles,
        log: vec![],
    });
    st.borrow().send_ext(ExtCmd::BtStatus);
}

// ------------------------------------------------------------------- wizard

fn field(
    key: &'static str,
    label: &'static str,
    choices: &'static [&'static str],
    value: String,
) -> EditField {
    EditField {
        key,
        label,
        choices,
        value,
    }
}

const YES_NO: &[&str] = &["する", "しない"];
const NO_YES: &[&str] = &["しない", "する"];

/// Default settings for a new QEMU VM or container.
pub(super) fn init_form(w: &mut WizardCtx, data_dir: Option<&Path>) {
    let ram = devman_core::hostcheck::default_ram_mb(devman_core::hostcheck::physical_memory());
    w.form = match w.backend {
        Backend::Qemu => vec![
            field("name", "名前（英数字 _ -）", &[], "qemu-vm".into()),
            field(
                "arch",
                "アーキテクチャ",
                &["aarch64", "x86_64"],
                "aarch64".into(),
            ),
            field("memory", "メモリ (MB)", &[], ram.to_string()),
            field("cpus", "CPU 数", &[], "4".into()),
            field("disk_gb", "新しいディスク (GB)", &[], "32".into()),
            field(
                "disk_path",
                "既存のディスク（空欄で新規作成）",
                &[],
                String::new(),
            ),
            field("iso", "インストール用 ISO（任意）", &[], String::new()),
            field(
                "adb_port",
                "adb の転送ポート（空欄で転送なし）",
                &[],
                "5655".into(),
            ),
        ],
        _ => {
            let port = data_dir
                .map(|d| ContainerRepo::new(d).next_port())
                .unwrap_or(5600);
            vec![
                field("name", "名前（英数字 _ -）", &[], "redroid16".into()),
                field("translation", "ARM アプリの変換", YES_NO, "する".into()),
                field(
                    "binfmt",
                    "binfmt_misc（ARM 実行ファイル）",
                    NO_YES,
                    "しない".into(),
                ),
                field("width", "画面の幅", &[], "1080".into()),
                field("height", "画面の高さ", &[], "1920".into()),
                field("dpi", "DPI", &[], "420".into()),
                field(
                    "memory",
                    "メモリ上限 (MB、0 で無制限)",
                    &[],
                    ram.to_string(),
                ),
                field("port", "adb ポート（127.0.0.1）", &[], port.to_string()),
            ]
        }
    };
    w.form_pushed = false;
    w.form_error.clear();
}

fn val<'a>(w: &'a WizardCtx, key: &str) -> &'a str {
    w.form
        .iter()
        .find(|f| f.key == key)
        .map(|f| f.value.trim())
        .unwrap_or("")
}

fn needs_license(w: &WizardCtx) -> bool {
    w.backend == Backend::Container && val(w, "translation") == "する"
}

fn needs_binfmt(w: &WizardCtx) -> bool {
    needs_license(w) && val(w, "binfmt") == "する"
}

pub(super) fn refresh_form(w: &mut WizardCtx) {
    if w.backend == Backend::AndroidEmulator || w.step != 1 {
        return;
    }
    if !w.form_pushed {
        w.win.set_form_fields(fields_model(&w.form));
        w.form_pushed = true;
    }
    w.win.set_form_note(ss(match w.backend {
        Backend::Qemu => "QEMU で起動するゲストのディスクとインストール用 ISO を指定します。aarch64 のゲストは x86_64 のホストではソフトウェアで動くため低速です。UEFI のファームウェア（edk2）は QEMU に含まれるものを使います。ゲストの OS は自分で用意してください。",
        _ => "Redroid（Android 16）を WSL2 の Docker で動かします（ベース: redroid/redroid:16.0.0-latest、ダイジェスト固定）。ARM 変換を使う場合は、SDK の API 36 x86_64 Google APIs / Play イメージから変換を取り出し、この PC 内でイメージを作ります（どこにも push しません）。adb のポートは 127.0.0.1 にだけ公開します。",
    }));
    w.win.set_needs_license(needs_license(w));
    w.win.set_needs_binfmt(needs_binfmt(w));
    w.win.set_form_error(ss(&w.form_error));
}

pub(super) fn form_ready(w: &WizardCtx) -> bool {
    if val(w, "name").is_empty() {
        return false;
    }
    w.backend != Backend::Container
        || (w.win.get_consent_privileged()
            && (!needs_license(w) || w.win.get_consent_license())
            && (!needs_binfmt(w) || w.win.get_consent_binfmt()))
}

fn num<T>(
    w: &WizardCtx,
    key: &str,
    label: &str,
    range: std::ops::RangeInclusive<T>,
) -> Result<T, String>
where
    T: std::str::FromStr + PartialOrd + std::fmt::Display,
{
    val(w, key)
        .parse::<T>()
        .ok()
        .filter(|v| range.contains(v))
        .ok_or_else(|| {
            format!(
                "{label} は {}〜{} で入力してください",
                range.start(),
                range.end()
            )
        })
}

fn existing_file(w: &WizardCtx, key: &str, label: &str) -> Result<Option<PathBuf>, String> {
    let v = val(w, key);
    if v.is_empty() {
        return Ok(None);
    }
    let p = PathBuf::from(v);
    if p.is_absolute() && p.is_file() {
        Ok(Some(p))
    } else {
        Err(format!(
            "{label} が見つかりません（絶対パスで指定してください）"
        ))
    }
}

fn qemu_from_form(w: &WizardCtx) -> Result<(QemuVm, u32), String> {
    let name = val(w, "name").to_string();
    if !qemu::valid_name(&name) {
        return Err("名前は英数字・_ - で 64 文字以内にしてください".into());
    }
    let disk = match existing_file(w, "disk_path", "既存のディスク")? {
        Some(p) => Disk::External(p),
        None => Disk::Managed,
    };
    let disk_gb = if disk == Disk::Managed {
        num(w, "disk_gb", "ディスク (GB)", 1..=4096)?
    } else {
        0
    };
    let adb_port = match val(w, "adb_port") {
        "" => None,
        _ => Some(num(w, "adb_port", "adb のポート", 1024..=65535)?),
    };
    Ok((
        QemuVm {
            name,
            arch: Arch::from_key(val(w, "arch")).unwrap_or(Arch::Aarch64),
            memory_mb: num(w, "memory", "メモリ", 512..=262_144)?,
            cpus: num(w, "cpus", "CPU 数", 1..=64)?,
            disk,
            iso: existing_file(w, "iso", "ISO")?,
            adb_port,
            dir: PathBuf::new(),
        },
        disk_gb,
    ))
}

fn container_from_form(w: &WizardCtx, s: &State) -> Result<NewContainer, String> {
    let name = val(w, "name").to_string();
    if !container::valid_name(&name) {
        return Err("名前は英数字・_ - で 40 文字以内にしてください".into());
    }
    if s.containers.iter().any(|(c, _)| c.name == name) {
        return Err(format!("{name} はすでにあります"));
    }
    let port = num(w, "port", "adb ポート", 1024..=65535)?;
    if s.containers.iter().any(|(c, _)| c.port == port) {
        return Err(format!("ポート {port} は別のコンテナが使っています"));
    }
    let translation = val(w, "translation") == "する";
    Ok(NewContainer {
        name,
        port,
        width: num(w, "width", "幅", 320..=4096)?,
        height: num(w, "height", "高さ", 320..=4096)?,
        dpi: num(w, "dpi", "DPI", 120..=640)?,
        memory_mb: num(w, "memory", "メモリ上限", 0..=262_144)?,
        translation,
        binfmt: translation && val(w, "binfmt") == "する",
    })
}

pub(super) fn finish_other(st: &Shared) {
    let mut s = st.borrow_mut();
    let Some(w) = s.wizard.as_ref() else { return };
    if !form_ready(w) {
        return;
    }
    let cmd = match w.backend {
        Backend::Qemu => qemu_from_form(w).map(|(vm, disk_gb)| ExtCmd::QemuCreate { vm, disk_gb }),
        _ => container_from_form(w, &s).map(|spec| ExtCmd::CtrCreate {
            job: s.next_job,
            // `arm_generation` below hands out this number for the new container.
            gen: s.next_gen,
            spec,
        }),
    };
    match cmd {
        Err(e) => {
            if let Some(w) = &mut s.wizard {
                w.form_error = e;
            }
            wizard_refresh(&mut s);
        }
        Ok(cmd) => {
            if let ExtCmd::CtrCreate { spec, .. } = &cmd {
                let key = VmKey::new(Backend::Container, &spec.name);
                s.arm_generation(&key);
                s.next_job += 1;
            }
            s.send_ext(cmd);
            if let Some(w) = s.wizard.take() {
                let _ = w.win.hide();
            }
        }
    }
}

/// Wizard callbacks for the method step and the QEMU / container settings.
pub(super) fn wire_wizard(win: &WizardDialog, st: &Shared) {
    win.on_select_backend({
        let st = st.clone();
        move |i| {
            let mut s = st.borrow_mut();
            let Some(b) = Backend::from_index(i).filter(|b| backend_usable(&s, *b)) else {
                return;
            };
            let mut dbl = false;
            if let Some(w) = &mut s.wizard {
                w.backend = b;
                dbl = double_click(&mut w.last_click, 200_000 + i);
            }
            if s.settings.last_backend != b.key() {
                s.settings.last_backend = b.key().to_string();
                if let Some(p) = &s.settings_path {
                    let _ = s.settings.save(p);
                }
            }
            wizard_refresh(&mut s);
            let win = s.wizard.as_ref().map(|w| w.win.clone_strong());
            drop(s);
            if let (true, Some(win)) = (dbl, win) {
                win.invoke_next();
            }
        }
    });
    win.on_form_edited({
        let st = st.clone();
        move |i, v| {
            let mut s = st.borrow_mut();
            if let Some(w) = &mut s.wizard {
                if let Some(f) = w.form.get_mut(i as usize) {
                    f.value = v.to_string();
                }
                w.form_error.clear();
            }
            wizard_refresh(&mut s);
        }
    });
    win.on_consent_changed({
        let st = st.clone();
        move || wizard_refresh(&mut st.borrow_mut())
    });
}

/// Ask before continuing with an image this host cannot boot. `true` when
/// the question is shown (the step does not advance yet).
pub(super) fn confirm_unbootable(st: &Shared) -> bool {
    let s = st.borrow();
    let Some(w) = &s.wizard else { return false };
    if w.backend != Backend::AndroidEmulator || w.step != 2 || w.unbootable_ok {
        return false;
    }
    let unbootable = w
        .image
        .as_deref()
        .and_then(|p| s.images.iter().find(|i| i.package == p))
        .is_some_and(|i| devman_core::armcompat::arm64_unbootable_on_x86(i, host_abi()));
    if !unbootable {
        return false;
    }
    let win = w.win.clone_strong();
    drop(s);
    let st2 = st.clone();
    show_prompt(
        st,
        "このホストでは起動できません",
        "選んだ arm64 のイメージは、x86_64 の PC のエミュレーターでは起動できません。ARM のアプリを動かすには「ARM アプリ対応」タブの x86_64 イメージを選んでください。\nそれでもこのイメージで作成しますか？",
        None,
        "このまま続ける",
        true,
        move |_| {
            if let Some(w) = &mut st2.borrow_mut().wizard {
                w.unbootable_ok = true;
            }
            win.invoke_next();
        },
    );
    true
}

// ------------------------------------------------------------------- events

pub(super) fn handle(ui: &MainWindow, st: &Shared, ev: Event) {
    match ev {
        Event::Others {
            qemu,
            containers,
            error,
        } => {
            let mut s = st.borrow_mut();
            s.qemu = qemu;
            s.containers = containers;
            s.others_refreshing = false;
            if error != s.others_error {
                if let Some(e) = &error {
                    set_status(ui, format!("エラー: {e}"));
                }
                s.others_error = error;
            }
            refresh_lists(ui, &s);
        }
        Event::HostInfo {
            lines,
            accel,
            qemu,
            container,
        } => {
            let mut s = st.borrow_mut();
            s.host_lines = lines;
            s.accel = accel;
            s.avail_qemu = qemu;
            s.avail_ctr = container;
            sync_diagnostics(ui, &s);
            wizard_refresh(&mut s);
            ui.set_vms(model(vm_rows(&s)));
        }
        Event::ArmChecked { key, gen, support } => {
            let mut s = st.borrow_mut();
            if s.arm_gen.get(&key) != Some(&gen) {
                return; // a newer check was started (or the device was recreated)
            }
            s.arm_gen.remove(&key);
            if key.backend == Backend::Container {
                s.ctr_arm.insert(key.name.clone(), support.clone());
            }
            set_status(
                ui,
                format!("{}: ARM アプリ — {}", key.name, support.describe()),
            );
            s.refreshing = false;
            ui.set_vms(model(vm_rows(&s)));
            drop(s);
            request_refresh(ui, st);
        }
        Event::ApkMismatch {
            serial,
            path,
            abis,
            device,
        } => {
            let st2 = st.clone();
            show_prompt(
                st,
                "この端末向けのネイティブコードがありません",
                &format!(
                    "アプリのネイティブコード: {}\n端末の ABI: {}\nインストールしても起動しない可能性があります（ARM アプリには ARM 変換のあるデバイスを使ってください）。",
                    abis.join(", "),
                    device.join(", ")
                ),
                None,
                "それでもインストール",
                true,
                move |_| {
                    st2.borrow().send_ext(ExtCmd::InstallApk {
                        serial: serial.clone(),
                        path: path.clone(),
                        force: true,
                    })
                },
            );
        }
        Event::Text { title, text } => {
            if let Some(c) = &st.borrow().log {
                if c.win.get_heading() == title.as_str() {
                    c.win.set_text(ss(text));
                }
            }
        }
        Event::FeatureResult(r) => {
            if let Some(f) = &st.borrow().features {
                let (msg, bad) = match r {
                    Ok(m) => (m, false),
                    Err(e) => (e, true),
                };
                f.win.set_status(ss(msg));
                f.win.set_status_error(bad);
            }
        }
        Event::Webcams(list) => {
            if let Some(f) = &st.borrow().features {
                if list.is_empty() {
                    f.win.set_status(ss("Web カメラが見つかりません"));
                    f.win.set_status_error(true);
                } else if f.win.get_webcam().is_empty() {
                    f.win.set_webcam(ss(&list[0]));
                }
                f.win.set_webcams(model(list.iter().map(ss).collect()));
            }
        }
        Event::CtrSize(name, size) => {
            if let Some(d) = &st.borrow().details {
                if d.get_heading() == format!("Details: {name}").as_str() {
                    let m = d.get_summary();
                    for i in 0..m.row_count() {
                        if let Some(mut kv) = m.row_data(i).filter(|kv| kv.k == "データのサイズ")
                        {
                            kv.v = ss(&size);
                            m.set_row_data(i, kv);
                        }
                    }
                }
            }
        }
        Event::BtStatus {
            python,
            installed,
            emulator,
        } => {
            if let Some(b) = &st.borrow().bt_win {
                b.win
                    .set_python(ss(python.map(|p| p.display().to_string()).unwrap_or_else(
                        || {
                            "見つかりません（Python 3.11 以上を python.org から導入してください）"
                                .into()
                        },
                    )));
                b.win.set_installed(installed);
                b.win.set_installing(false);
                let v = emulator.unwrap_or_default();
                b.win.set_emulator_note(ss(if btbridge::version_at_least(&v, &btbridge::MIN_EMULATOR) {
                    format!("✓ エミュレーター {v}（33.1.4.0 以上が必要）")
                } else {
                    format!("✕ エミュレーター {}（33.1.4.0 以上が必要です。SDK を更新してください）", if v.is_empty() { "未検出" } else { &v })
                }));
            }
        }
        Event::BtLog(line) => {
            if let Some(b) = &mut st.borrow_mut().bt_win {
                b.log.push(line);
                if b.log.len() > 30 {
                    b.log.remove(0);
                }
                b.win.set_log(ss(b.log.join("\n")));
            }
        }
        Event::BtDongles(r) => {
            if let Some(b) = &mut st.borrow_mut().bt_win {
                match r {
                    Ok(list) if list.is_empty() => {
                        b.win.set_error(ss("ドングルが見つかりません（WinUSB ドライバーへの切り替えを確認してください）"))
                    }
                    Ok(list) => {
                        let current = usize::try_from(b.win.get_dongle_index())
                            .ok()
                            .and_then(|i| b.dongles.get(i))
                            .map(|d| d.index);
                        let idx = current
                            .and_then(|c| list.iter().position(|d| d.index == c))
                            .unwrap_or(0);
                        b.win.set_dongles(model(list.iter().map(|d| ss(d.label())).collect()));
                        b.win.set_dongle_index(idx as i32);
                        b.win.set_error(ss(""));
                        b.dongles = list;
                    }
                    Err(e) => b.win.set_error(ss(e)),
                }
            }
        }
        _ => {}
    }
}

//! Glue between the Slint UI and devman-core.

mod backends;

use crate::ext::{self, ExtCmd};
use crate::worker::{self, Cmd, DlState, Event, SetupJob};
use crate::*;
use devman_core::avd::android_version;
use devman_core::bridge::DeviceDefinition;
use devman_core::btbridge::BridgeManager;
use devman_core::container::ContainerVm;
use devman_core::installer::{self, JdkPackage, Manifest, VcRedistPackage};
use devman_core::qemu::QemuVm;
use devman_core::settings::{self as cfg, Settings};
use devman_core::{
    api_label, format_size, AdbDevice, DeviceBridge, DeviceProps, DeviceState, FormFactor,
    LaunchOptions, SystemImage, VirtualDevice,
};
use devman_core::{ArmSupport, Availability, Backend, VmKey};
use slint::{ModelRc, SharedString, VecModel};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::Mutex;

type Shared = Rc<RefCell<State>>;

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn ss(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

/// Editable `config.ini` fields: (key, label, choices — empty means free text).
const EDIT_FIELDS: &[(&str, &str, &[&str])] = &[
    ("hw.ramSize", "RAM (MB)", &[]),
    ("vm.heapSize", "VM ヒープ (MB)", &[]),
    ("disk.dataPartition.size", "内部ストレージ（例: 6G）", &[]),
    ("sdcard.size", "SD カード（例: 512M）", &[]),
    (
        "hw.gpu.mode",
        "グラフィックス",
        &[
            "auto",
            "host",
            "swiftshader_indirect",
            "angle_indirect",
            "off",
        ],
    ),
    (
        "hw.camera.front",
        "前面カメラ",
        &["none", "emulated", "webcam0"],
    ),
    (
        "hw.camera.back",
        "背面カメラ",
        &["none", "emulated", "webcam0"],
    ),
    (
        "hw.initialOrientation",
        "初期の向き",
        &["portrait", "landscape"],
    ),
    ("hw.keyboard", "ハードウェアキーボード", &["yes", "no"]),
    ("showDeviceFrame", "デバイスフレーム表示", &["yes", "no"]),
];

struct JobInfo {
    id: u64,
    name: String,
    status: String,
    pct: f32,
    failed: bool,
    finished: bool,
}

#[derive(Clone)]
struct EditField {
    key: &'static str,
    label: &'static str,
    choices: &'static [&'static str],
    value: String,
}

fn fields_from(config: &BTreeMap<String, String>) -> Vec<EditField> {
    EDIT_FIELDS
        .iter()
        .map(|(key, label, choices)| EditField {
            key,
            label,
            choices,
            value: config.get(*key).cloned().unwrap_or_default(),
        })
        .collect()
}

/// Initial values offered in the wizard's Advanced Settings.
const WIZARD_DEFAULTS: &[(&str, &str)] = &[
    ("hw.ramSize", "2048"),
    ("vm.heapSize", "256"),
    ("disk.dataPartition.size", "6G"),
    ("sdcard.size", "512M"),
    ("hw.gpu.mode", "auto"),
    ("hw.camera.front", "emulated"),
    ("hw.camera.back", "emulated"),
    ("hw.initialOrientation", "portrait"),
    ("hw.keyboard", "yes"),
    ("showDeviceFrame", "yes"),
];

fn fields_model(fields: &[EditField]) -> ModelRc<FieldRow> {
    model(
        fields
            .iter()
            .map(|f| FieldRow {
                label: ss(f.label),
                value: ss(&f.value),
                // Leading "" lets an unset value show as blank instead of forcing a choice.
                choices: model(if f.choices.is_empty() {
                    vec![]
                } else {
                    std::iter::once(ss(""))
                        .chain(f.choices.iter().map(ss))
                        .collect()
                }),
            })
            .collect(),
    )
}

fn fields_to_map(fields: &[EditField]) -> BTreeMap<String, String> {
    fields
        .iter()
        .filter(|f| !f.value.trim().is_empty())
        .map(|f| (f.key.to_string(), f.value.trim().to_string()))
        .collect()
}

/// `API 34 · Android 14` (compact form for table cells).
fn api_short(api: &str) -> String {
    match android_version(api).and_then(|v| v.split(' ').next().map(str::to_string)) {
        Some(v) => format!("API {api} · Android {v}"),
        None => format!("API {api}"),
    }
}

fn host_abi() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64-v8a"
    } else {
        "x86_64"
    }
}

struct EditCtx {
    win: EditDialog,
    name: String,
    fields: Vec<EditField>,
}

struct SnapCtx {
    win: SnapshotsDialog,
    name: String,
}

struct LogCtx {
    win: LogDialog,
}

struct SetupCtx {
    win: SetupDialog,
    info: Option<(
        Option<Manifest>,
        Option<JdkPackage>,
        Option<VcRedistPackage>,
    )>,
    log: Vec<String>,
}

struct WizardCtx {
    win: WizardDialog,
    /// 0 = method; AVD 1–3; QEMU / container 1.
    step: i32,
    backend: Backend,
    /// QEMU / container settings.
    form: Vec<EditField>,
    form_pushed: bool,
    form_error: String,
    /// The user confirmed an image this host cannot boot.
    unbootable_ok: bool,
    category: i32,
    search: String,
    device: Option<usize>,
    image_tab: i32,
    image: Option<String>,
    name: String,
    fields: Vec<EditField>,
    fields_pushed: bool,
    visible_defs: Vec<usize>,
    visible_images: Vec<usize>,
    last_click: Option<(i32, std::time::Instant)>,
}

struct FeatCtx {
    win: FeaturesDialog,
    key: VmKey,
}

struct BtCtx {
    win: BluetoothDialog,
    avd: String,
    dongles: Vec<devman_core::btbridge::Dongle>,
    log: Vec<String>,
}

pub struct State {
    bridge: Arc<SdkBridge>,
    runner: Arc<SystemRunner>,
    env: Env,
    tx: Sender<Event>,
    virtuals: Vec<VirtualDevice>,
    physical: Vec<AdbDevice>,
    props: HashMap<String, DeviceProps>,
    props_requested: HashSet<String>,
    search: String,
    filter: usize,
    defs: Vec<DeviceDefinition>,
    images: Vec<SystemImage>,
    defs_loaded: bool,
    images_loaded: bool,
    progress: String,
    java_missing: bool,
    vc_missing: bool,
    refreshing: bool,
    edit: Option<EditCtx>,
    details: Option<DetailsDialog>,
    prompt: Option<PromptDialog>,
    snaps: Option<SnapCtx>,
    log: Option<LogCtx>,
    download: Option<DownloadDialog>,
    jobs: Vec<JobInfo>,
    next_job: u64,
    setup: Option<SetupCtx>,
    wizard: Option<WizardCtx>,
    settings: Settings,
    settings_path: Option<PathBuf>,
    /// Where `devman.log` goes when logging is on.
    log_file: Option<PathBuf>,
    /// Logging forced on by `DEVMAN_LOG_DIR` (debug launchers).
    log_forced: bool,
    settings_win: Option<SettingsDialog>,
    /// `<data dir>` (QEMU VMs, containers, Bumble, caches).
    data_dir: Option<PathBuf>,
    qemu: Vec<(QemuVm, bool)>,
    containers: Vec<(ContainerVm, Option<bool>)>,
    others_error: Option<String>,
    others_refreshing: bool,
    /// 0 = all, else `Backend::ALL[i - 1]`.
    backend_filter: usize,
    arm_only: bool,
    /// Extra diagnostics (acceleration, QEMU, container conditions).
    host_lines: Vec<String>,
    accel: bool,
    avail_qemu: Availability,
    avail_ctr: Availability,
    /// Latest ARM check per device; older results are discarded.
    arm_gen: HashMap<VmKey, u64>,
    next_gen: u64,
    /// Checked ARM support of containers (not stored on disk).
    ctr_arm: HashMap<String, ArmSupport>,
    bt: Arc<Mutex<BridgeManager>>,
    /// AVDs seen running with a Bluetooth bridge (stop it when they exit).
    bt_seen: HashSet<String>,
    features: Option<FeatCtx>,
    bt_win: Option<BtCtx>,
}

fn java_missing_for(env: &Env) -> bool {
    let jh = std::env::var_os("JAVA_HOME").map(PathBuf::from);
    let local = env
        .bundled_jdk_dir()
        .and_then(|d| installer::local_java_home(&d));
    !(local.is_some()
        || installer::java_available(jh.as_deref(), std::env::var_os("PATH").as_deref()))
}

impl State {
    pub fn new(
        bridge: Arc<SdkBridge>,
        runner: Arc<SystemRunner>,
        env: Env,
        tx: Sender<Event>,
    ) -> Self {
        let java_missing = java_missing_for(&env);
        let vc_missing = installer::needs_vcredist();
        let data_dir = env
            .bundled_sdk_dir()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf);
        let bt = Arc::new(Mutex::new(BridgeManager::new(
            data_dir.as_deref().unwrap_or(Path::new(".")),
        )));
        Self {
            bridge,
            runner,
            env,
            tx,
            virtuals: vec![],
            physical: vec![],
            props: HashMap::new(),
            props_requested: HashSet::new(),
            search: String::new(),
            filter: 0,
            defs: vec![],
            images: vec![],
            defs_loaded: false,
            images_loaded: false,
            progress: String::new(),
            java_missing,
            vc_missing,
            refreshing: false,
            edit: None,
            details: None,
            prompt: None,
            snaps: None,
            log: None,
            download: None,
            jobs: vec![],
            next_job: 1,
            setup: None,
            wizard: None,
            settings: Settings::default(),
            settings_path: None,
            log_file: None,
            log_forced: false,
            settings_win: None,
            data_dir,
            qemu: vec![],
            containers: vec![],
            others_error: None,
            others_refreshing: false,
            backend_filter: 0,
            arm_only: false,
            host_lines: vec![],
            accel: false,
            avail_qemu: Availability::NeedsSetup(vec!["確認中…".into()]),
            avail_ctr: Availability::NeedsSetup(vec!["確認中…".into()]),
            arm_gen: HashMap::new(),
            next_gen: 1,
            ctr_arm: HashMap::new(),
            bt,
            bt_seen: HashSet::new(),
            features: None,
            bt_win: None,
        }
    }

    /// Bluetooth bridges started by this window (stopped when devman exits).
    pub fn bt_manager(&self) -> Arc<Mutex<BridgeManager>> {
        self.bt.clone()
    }

    pub fn data_dir(&self) -> Option<&Path> {
        self.data_dir.as_deref()
    }

    /// Use the saved settings and apply them to the runner and bridge.
    pub fn configure(
        &mut self,
        settings: Settings,
        settings_path: Option<PathBuf>,
        log_file: PathBuf,
        log_forced: bool,
    ) {
        self.settings = settings;
        self.settings_path = settings_path;
        self.log_file = Some(log_file);
        self.log_forced = log_forced;
        self.apply_settings();
    }

    fn logging_on(&self) -> bool {
        self.settings.log_enabled || self.log_forced
    }

    fn apply_settings(&self) {
        let on = self.logging_on();
        self.runner
            .set_log_file(self.log_file.clone().filter(|_| on));
        self.bridge.set_raw_logs(on);
        self.bridge.set_size_limit(self.settings.disk_limit_bytes());
    }

    fn send(&self, cmd: Cmd) {
        worker::spawn(self.bridge.clone(), cmd, self.tx.clone());
    }

    fn ext_ctx(&self) -> ext::Ctx {
        ext::Ctx {
            bridge: self.bridge.clone(),
            runner: self.runner.clone(),
            data_dir: self.data_dir.clone(),
            settings: self.settings.clone(),
            bt: self.bt.clone(),
        }
    }

    fn send_ext(&self, cmd: ExtCmd) {
        ext::spawn(self.ext_ctx(), cmd, self.tx.clone());
    }

    /// New generation for an ARM check of `key`; earlier pending results become stale.
    fn arm_generation(&mut self, key: &VmKey) -> u64 {
        let g = self.next_gen;
        self.next_gen += 1;
        self.arm_gen.insert(key.clone(), g);
        g
    }

    fn sdk_install_dir(&self) -> Option<PathBuf> {
        self.env.bundled_sdk_dir().map(|p| p.to_path_buf())
    }

    fn avd(&self, name: &str) -> Option<&VirtualDevice> {
        self.virtuals.iter().find(|v| v.avd.name == name)
    }
}

// ----------------------------------------------------------------- main window

pub fn sync_diagnostics(ui: &MainWindow, st: &State) {
    let d = &st.bridge.diag;
    let mut missing = Vec::new();
    if !d.sdk_exists {
        missing.push("Android SDK");
    } else if d.tool(devman_core::sdk::Tool::SdkManager).is_none() {
        missing.push("Command-line Tools");
    }
    for t in d
        .tools
        .iter()
        .filter(|t| t.path.is_none() && t.tool != devman_core::sdk::Tool::SdkManager)
    {
        missing.push(t.tool.name());
    }
    if st.java_missing {
        missing.push("Java (JDK)");
    }
    if st.vc_missing {
        missing.push("Visual C++ ランタイム");
    }
    ui.set_setup_needed(!missing.is_empty());
    ui.set_setup_missing(ss(missing.join("、")));

    let mut lines = Vec::new();
    lines.push(format!(
        "SDK: {}",
        d.sdk
            .as_ref()
            .map(|s| s.path.display().to_string())
            .unwrap_or_else(|| "未検出".into())
    ));
    lines.push(format!(
        "AVD ホーム: {}",
        d.avd_home
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "未検出".into())
    ));
    for t in &d.tools {
        lines.push(match &t.path {
            Some(p) => format!("✔ {}: {}", t.tool.name(), p.display()),
            None => format!("✘ {}: 未検出", t.tool.name()),
        });
    }
    lines.push(format!(
        "Java: {}",
        if st.java_missing { "未検出" } else { "OK" }
    ));
    if cfg!(windows) {
        lines.push(format!(
            "Visual C++ ランタイム: {}",
            if st.vc_missing { "未検出" } else { "OK" }
        ));
    }
    lines.extend(d.problems());
    lines.extend(st.host_lines.iter().cloned());
    ui.set_diag_text(ss(lines.join("\n")));
}

/// `<backend key>:<name>` used by the UI rows.
fn row_key(backend: Backend, name: &str) -> String {
    format!("{}:{name}", backend.key())
}

fn parse_key(key: &str) -> Option<VmKey> {
    let (b, n) = key.split_once(':')?;
    Some(VmKey::new(Backend::from_key(b)?, n))
}

fn avd_row(v: &VirtualDevice) -> VmRow {
    let a = &v.avd;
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
    if devman_core::profile::Profile::load(&a.dir)
        .bluetooth
        .enabled
    {
        sub.push("BT ブリッジ".into());
    }
    if let Some(s) = &v.running_serial {
        sub.push(s.clone());
    }
    VmRow {
        key: ss(row_key(Backend::AndroidEmulator, &a.name)),
        name: ss(&a.name),
        title: ss(&a.display_name),
        subtitle: ss(sub.join(" · ")),
        kind: ss(a.form_factor.label()),
        api: ss(a
            .api
            .as_deref()
            .map(api_short)
            .unwrap_or_else(|| "?".into())),
        abi: ss(a.abi.as_deref().unwrap_or("?")),
        size: ss(format_size(a.disk_size)),
        running: v.running_serial.is_some(),
        backend: Backend::AndroidEmulator.index(),
        arm: v.arm.code(),
        arm_label: ss(v.arm.badge()),
        accel: ss(""),
    }
}

fn vm_rows(st: &State) -> Vec<VmRow> {
    let q = st.search.to_lowercase();
    let form = if st.filter == 0 {
        None
    } else {
        FormFactor::ALL.get(st.filter - 1).copied()
    };
    let backend = st
        .backend_filter
        .checked_sub(1)
        .and_then(|i| Backend::ALL.get(i).copied());
    let mut rows: Vec<(VmRow, bool)> = st
        .virtuals
        .iter()
        .filter(|v| form.is_none_or(|f| v.avd.form_factor == f))
        .filter(|v| {
            q.is_empty()
                || v.avd.display_name.to_lowercase().contains(&q)
                || v.avd.name.to_lowercase().contains(&q)
        })
        .map(|v| (avd_row(v), v.arm.runs_arm64()))
        .collect();
    // QEMU VMs and containers have no form factor: shown under "All types" and Phone.
    if form.is_none_or(|f| f == FormFactor::Phone) {
        rows.extend(
            backends::other_rows(st)
                .into_iter()
                .filter(|(r, _)| q.is_empty() || r.name.to_lowercase().contains(&q)),
        );
    }
    rows.into_iter()
        .filter(|(r, _)| backend.is_none_or(|b| r.backend == b.index()))
        .filter(|(_, arm)| !st.arm_only || *arm)
        .map(|(r, _)| r)
        .collect()
}

fn phys_rows(st: &State) -> Vec<PhysRow> {
    let own = backends::own_serials(st);
    st.physical
        .iter()
        .filter(|d| !d.is_emulator() && !own.contains(&d.serial))
        .map(|d| {
            let p = st.props.get(&d.serial);
            let title = match p {
                Some(p) if !p.model.is_empty() => {
                    format!("{} {}", p.manufacturer, p.model).trim().to_string()
                }
                _ => d.model.clone().unwrap_or_else(|| "-".into()),
            };
            let android = match p {
                Some(p) if !p.release.is_empty() => format!("{} (API {})", p.release, p.sdk),
                _ => "-".into(),
            };
            let (status, kind) = match d.state {
                DeviceState::Device => ("Online".to_string(), 0),
                DeviceState::Unauthorized => ("Unauthorized（端末側で許可）".to_string(), 1),
                DeviceState::Offline => ("Offline".to_string(), 2),
                DeviceState::Other => (d.raw_state.clone(), 3),
            };
            PhysRow {
                title: ss(title),
                serial: ss(&d.serial),
                android: ss(android),
                status: ss(status),
                status_kind: kind,
                can_disconnect: d.serial.contains(':'),
            }
        })
        .collect()
}

fn image_rows(images: &[&SystemImage], selected: Option<&str>) -> Vec<ImageRow> {
    images
        .iter()
        .map(|i| ImageRow {
            release: ss(android_version(&i.api)
                .map(|v| format!("Android {v}"))
                .unwrap_or_else(|| i.api.clone())),
            api: ss(&i.api),
            abi: ss(&i.abi),
            target: ss(i.target_label()),
            installed: i.installed,
            selected: selected == Some(i.package.as_str()),
            package: ss(&i.package),
            arm: ss(devman_core::armcompat::arm_column(
                &devman_core::armcompat::image_arm_support(i),
            )),
            note: ss(devman_core::armcompat::image_note(i, host_abi())),
        })
        .collect()
}

fn refresh_lists(ui: &MainWindow, st: &State) {
    backends::sync_features(st);
    ui.set_vms(model(vm_rows(st)));
    ui.set_phys(model(phys_rows(st)));
    let mut all: Vec<&SystemImage> = st.images.iter().collect();
    all.sort_by_key(|i| std::cmp::Reverse(i.api_sort_key()));
    ui.set_images(model(image_rows(&all, None)));
    ui.set_progress_text(ss(&st.progress));
}

pub fn request_refresh(ui: &MainWindow, st: &Shared) {
    let mut s = st.borrow_mut();
    if !s.others_refreshing {
        s.others_refreshing = true;
        s.send_ext(ExtCmd::Others);
    }
    if s.refreshing {
        return;
    }
    s.refreshing = true;
    s.send(Cmd::Refresh);
    let _ = ui;
}

/// Host checks for the diagnostics and the wizard (once at start-up, and on demand).
pub fn request_host_checks(st: &Shared) {
    st.borrow().send_ext(ExtCmd::HostChecks);
}

fn set_status(ui: &MainWindow, msg: impl AsRef<str>) {
    ui.set_status(ss(msg));
}

pub fn wire(ui: &MainWindow, st: &Shared) {
    let mut opts = vec![ss("All types")];
    opts.extend(FormFactor::ALL.iter().map(|f| ss(f.label())));
    ui.set_filter_options(model(opts));

    ui.on_refresh({
        let (weak, st) = (ui.as_weak(), st.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                st.borrow_mut().refreshing = false;
                request_refresh(&ui, &st);
            }
        }
    });
    ui.on_search_changed({
        let (weak, st) = (ui.as_weak(), st.clone());
        move |t| {
            st.borrow_mut().search = t.to_string();
            if let Some(ui) = weak.upgrade() {
                ui.set_vms(model(vm_rows(&st.borrow())));
            }
        }
    });
    ui.on_filter_changed({
        let (weak, st) = (ui.as_weak(), st.clone());
        move |i| {
            st.borrow_mut().filter = i.max(0) as usize;
            if let Some(ui) = weak.upgrade() {
                ui.set_vms(model(vm_rows(&st.borrow())));
            }
        }
    });
    ui.on_backend_filter_changed({
        let (weak, st) = (ui.as_weak(), st.clone());
        move |i| {
            st.borrow_mut().backend_filter = i.max(0) as usize;
            if let Some(ui) = weak.upgrade() {
                ui.set_vms(model(vm_rows(&st.borrow())));
            }
        }
    });
    ui.on_arm_only_changed({
        let (weak, st) = (ui.as_weak(), st.clone());
        move |on| {
            st.borrow_mut().arm_only = on;
            if let Some(ui) = weak.upgrade() {
                ui.set_vms(model(vm_rows(&st.borrow())));
            }
        }
    });
    ui.on_launch({
        let st = st.clone();
        move |key, mode| {
            let Some(key) = parse_key(&key) else { return };
            match key.backend {
                Backend::AndroidEmulator => launch_avd(
                    &st,
                    &key.name,
                    LaunchOptions {
                        cold_boot: mode == 1,
                        wipe_data: mode == 2,
                        ..Default::default()
                    },
                ),
                _ => backends::launch_other(&st, &key, mode),
            }
        }
    });
    ui.on_halt({
        let st = st.clone();
        move |key| {
            let Some(key) = parse_key(&key) else { return };
            let s = st.borrow();
            match key.backend {
                Backend::AndroidEmulator => {
                    if let Some(serial) = s.avd(&key.name).and_then(|v| v.running_serial.clone()) {
                        s.send(Cmd::Stop(serial));
                    }
                }
                _ => backends::halt_other(&s, &key),
            }
        }
    });
    ui.on_more({
        let (weak, st) = (ui.as_weak(), st.clone());
        move |key, action| {
            let Some(key) = parse_key(&key) else { return };
            if let Some(ui) = weak.upgrade() {
                match key.backend {
                    Backend::AndroidEmulator => more_action(&ui, &st, &key.name, action.as_str()),
                    _ => backends::more_other(&ui, &st, &key, action.as_str()),
                }
            }
        }
    });
    ui.on_disconnect({
        let st = st.clone();
        move |serial| st.borrow().send(Cmd::Disconnect(serial.to_string()))
    });
    ui.on_list_images({
        let st = st.clone();
        move || st.borrow().send(Cmd::ListImages)
    });
    ui.on_install_image({
        let st = st.clone();
        move |pkg| {
            st.borrow_mut().progress.clear();
            st.borrow().send(Cmd::InstallImage(pkg.to_string()));
        }
    });
    ui.on_pair({
        let (weak, st) = (ui.as_weak(), st.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                st.borrow().send(Cmd::Pair(
                    ui.get_pair_addr().trim().to_string(),
                    ui.get_pair_code().trim().to_string(),
                ));
            }
        }
    });
    ui.on_connect({
        let (weak, st) = (ui.as_weak(), st.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                st.borrow()
                    .send(Cmd::Connect(ui.get_connect_addr().trim().to_string()));
            }
        }
    });
    ui.on_create_device({
        let (weak, st) = (ui.as_weak(), st.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                open_wizard(&ui, &st);
            }
        }
    });
    ui.on_open_settings({
        let st = st.clone();
        move || open_settings(&st)
    });
    ui.on_open_setup({
        let (weak, st) = (ui.as_weak(), st.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                open_setup(&ui, &st, false);
            }
        }
    });
    ui.on_open_resetup({
        let (weak, st) = (ui.as_weak(), st.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                open_setup(&ui, &st, true);
            }
        }
    });
}

fn more_action(ui: &MainWindow, st: &Shared, name: &str, action: &str) {
    match action {
        "disk" => {
            let dir = st.borrow().avd(name).map(|v| v.avd.dir.clone());
            if let Some(dir) = dir {
                use devman_core::CommandRunner;
                // Absolute path: never a same-named program found through PATH.
                let r = devman_core::syspath::folder_opener().and_then(|prog| {
                    st.borrow()
                        .runner
                        .spawn_detached(&prog, &[dir.display().to_string()], None)
                });
                if let Err(e) = r {
                    set_status(ui, format!("エラー: フォルダを開けません: {e}"));
                }
            }
        }
        "details" => open_details(st, name),
        "edit" => open_edit(st, name),
        "duplicate" => open_duplicate(ui, st, name),
        "snapshots" => {
            open_snapshots(st, name);
            st.borrow().send(Cmd::Snapshots(name.to_string()));
        }
        "logs" => open_log(st, name),
        "delete" => open_delete(ui, st, name),
        "apk" | "features" | "verify-arm" | "bluetooth" => {
            backends::guest_action(ui, st, &VmKey::new(Backend::AndroidEmulator, name), action)
        }
        _ => {}
    }
}

/// Start an AVD (Bluetooth bridge, microphone from its profile) and check
/// ARM support once it has booted when the image is expected to translate.
fn launch_avd(st: &Shared, name: &str, opts: LaunchOptions) {
    let mut s = st.borrow_mut();
    let key = VmKey::new(Backend::AndroidEmulator, name);
    let verify = s
        .avd(name)
        .is_some_and(|v| v.arm == ArmSupport::LikelyTranslated)
        .then(|| s.arm_generation(&key));
    s.send_ext(ExtCmd::LaunchAvd {
        name: name.to_string(),
        opts,
        verify,
    });
}

// ---------------------------------------------------------------------- events

pub fn handle_event(ui: &MainWindow, st: &Shared, ev: Event) {
    match ev {
        Event::Refreshed {
            virtuals,
            physical,
            adb_error,
        } => {
            let wanted: Vec<String> = {
                let mut s = st.borrow_mut();
                backends::stop_finished_bridges(&mut s, &virtuals);
                s.virtuals = virtuals;
                s.physical = physical;
                s.refreshing = false;
                let wanted: Vec<String> = s
                    .physical
                    .iter()
                    .filter(|d| {
                        !d.is_emulator()
                            && d.state == DeviceState::Device
                            && !s.props_requested.contains(&d.serial)
                    })
                    .map(|d| d.serial.clone())
                    .collect();
                s.props_requested.extend(wanted.iter().cloned());
                wanted
            };
            ui.set_adb_error(ss(adb_error.unwrap_or_default()));
            for serial in wanted {
                st.borrow().send(Cmd::DeviceProps(serial));
            }
            refresh_lists(ui, &st.borrow());
        }
        Event::Status(s) => {
            set_status(ui, s);
            st.borrow_mut().refreshing = false;
            request_refresh(ui, st);
        }
        Event::Error(e) => {
            eprintln!("error: {e}");
            st.borrow_mut().refreshing = false;
            set_status(ui, format!("エラー: {e}"));
            {
                let mut s = st.borrow_mut();
                if s.wizard.is_some() {
                    s.progress = format!("エラー: {e}");
                    wizard_refresh(&mut s);
                }
            }
            if let Some(sc) = &mut st.borrow_mut().setup {
                if sc.win.get_loading() {
                    sc.win.set_loading(false);
                    sc.win.set_error(ss(&e));
                }
            }
        }
        Event::Snapshots(name, list) => {
            let s = st.borrow();
            if let Some(sc) = s.snaps.as_ref().filter(|c| c.name == name) {
                sc.win.set_snapshots(model(list.iter().map(ss).collect()));
            }
        }
        Event::Defs(d) => {
            st.borrow_mut().defs = d;
            st.borrow_mut().defs_loaded = true;
            wizard_refresh(&mut st.borrow_mut());
        }
        Event::Images(i) => {
            {
                let mut s = st.borrow_mut();
                s.images = i;
                s.images_loaded = true;
                s.progress.clear();
                wizard_refresh(&mut s);
            }
            ui.set_progress_text(ss(""));
            refresh_lists(ui, &st.borrow());
        }
        Event::Download { job, name, state } => {
            {
                let mut s = st.borrow_mut();
                if !s.jobs.iter().any(|j| j.id == job) {
                    s.jobs.push(JobInfo {
                        id: job,
                        name,
                        status: String::new(),
                        pct: -1.0,
                        failed: false,
                        finished: false,
                    });
                }
                if let Some(j) = s.jobs.iter_mut().find(|j| j.id == job) {
                    match state {
                        DlState::Queued => j.status = "待機中…".into(),
                        DlState::Running { text, pct } => {
                            if !text.is_empty() {
                                j.status = text;
                            }
                            j.pct = pct.unwrap_or(-1.0);
                        }
                        DlState::Creating => {
                            j.status = "AVD を作成中…".into();
                            j.pct = -1.0;
                        }
                        DlState::Done => {
                            j.status = "完了".into();
                            j.finished = true;
                        }
                        DlState::Failed(e) => {
                            j.status = e;
                            j.failed = true;
                        }
                    }
                }
            }
            sync_downloads(st);
        }
        Event::Progress(l) => {
            let mut s = st.borrow_mut();
            s.progress = l;
            ui.set_progress_text(ss(&s.progress));
            wizard_refresh(&mut s);
        }
        Event::Props(serial, p) => {
            st.borrow_mut().props.insert(serial, p);
            ui.set_phys(model(phys_rows(&st.borrow())));
        }
        Event::SetupInfo { manifest, jdk, vc } => setup_info(st, manifest, jdk, vc),
        Event::Others { .. }
        | Event::HostInfo { .. }
        | Event::ArmChecked { .. }
        | Event::ApkMismatch { .. }
        | Event::Text { .. }
        | Event::FeatureResult(_)
        | Event::Webcams(_)
        | Event::CtrSize(..)
        | Event::BtStatus { .. }
        | Event::BtLog(_)
        | Event::BtDongles(_) => backends::handle(ui, st, ev),
        Event::SetupProgress { label, done, total } => {
            if let Some(sc) = &st.borrow().setup {
                let frac = total
                    .filter(|t| *t > 0)
                    .map(|t| done as f32 / t as f32)
                    .unwrap_or(-1.0);
                sc.win.set_progress(frac);
                sc.win.set_progress_label(ss(format!(
                    "{label}: {:.0} MB",
                    done as f64 / 1_048_576.0
                )));
            }
        }
        Event::SetupLog(l) => {
            eprintln!("setup: {l}");
            if let Some(sc) = &mut st.borrow_mut().setup {
                sc.log.push(l);
                if sc.log.len() > 200 {
                    sc.log.remove(0);
                }
                sc.win.set_progress(-1.0);
                sc.win
                    .set_progress_label(ss(sc.log.last().cloned().unwrap_or_default()));
                sc.win.set_log(ss(sc.log.join("\n")));
            }
        }
        Event::DiskUsage(sizes) => {
            let s = st.borrow();
            if let Some(w) = &s.settings_win {
                let used = sizes.iter().map(|(_, n)| n).sum();
                w.set_usage(ss(format!(
                    "{}（{}）",
                    usage_text(used, s.settings.disk_limit_bytes()),
                    cfg::sizes_text(&sizes)
                )));
            }
        }
        Event::SetupDone(res) => {
            let mut s = st.borrow_mut();
            match res {
                Ok(()) => {
                    let root = s.sdk_install_dir();
                    let mut diag = Diagnostics::detect(root.as_deref(), &s.env);
                    // A fresh install has no AVD folder yet; create it (as Android
                    // Studio does) instead of reporting it as a problem.
                    if let Some(h) = diag.avd_home.clone().filter(|_| !diag.avd_home_exists) {
                        if std::fs::create_dir_all(&h).is_ok() {
                            diag = Diagnostics::detect(root.as_deref(), &s.env);
                        }
                    }
                    s.bridge = Arc::new(s.bridge.rebuild(diag));
                    s.java_missing = java_missing_for(&s.env);
                    s.vc_missing = installer::needs_vcredist();
                    let mut report = vec!["セットアップが完了しました。".to_string()];
                    report.extend(
                        s.bridge
                            .diag
                            .problems()
                            .into_iter()
                            .map(|p| format!("注意: {p}")),
                    );
                    if s.vc_missing {
                        report.push("注意: Visual C++ ランタイムがまだ見つかりません（再起動が必要な場合があります）".into());
                    }
                    for line in &report {
                        eprintln!("setup: {line}");
                    }
                    if let Some(sc) = &mut s.setup {
                        sc.win.set_result(ss(report.join("\n")));
                        sc.log.extend(report);
                        sc.win.set_log(ss(sc.log.join("\n")));
                        sc.win.set_running(false);
                        sc.win.set_done(true);
                    }
                    sync_diagnostics(ui, &s);
                    set_status(ui, "SDK をセットアップしました");
                }
                Err(e) => {
                    if let Some(sc) = &s.setup {
                        sc.win.set_running(false);
                        sc.win.set_error(ss(&e));
                    }
                    set_status(ui, format!("エラー: {e}"));
                }
            }
            s.refreshing = false;
            drop(s);
            request_refresh(ui, st);
        }
    }
}

// --------------------------------------------------------------------- dialogs

fn open_details(st: &Shared, name: &str) {
    let mut s = st.borrow_mut();
    let Some(v) = s.avd(name).cloned() else {
        return;
    };
    let a = &v.avd;
    let kv = |k: &str, v: String| KV { k: ss(k), v: ss(v) };
    let win = DetailsDialog::new().expect("dialog");
    win.set_heading(ss(format!("Details: {}", a.display_name)));
    win.set_backend(Backend::AndroidEmulator.index());
    win.set_arm(v.arm.code());
    win.set_arm_label(ss(v.arm.badge()));
    let profile = devman_core::profile::Profile::load(&a.dir);
    let arm_text = match &profile.arm_verified {
        Some(av) if matches!(v.arm, ArmSupport::Translated { .. }) => format!(
            "{}（確認: {}）",
            v.arm.describe(),
            devman_core::profile::format_time(av.at)
        ),
        _ => v.arm.describe(),
    };
    win.set_summary(model(vec![
        kv("Name", a.name.clone()),
        kv("Type", a.form_factor.label().into()),
        kv(
            "API",
            a.api
                .as_deref()
                .map(api_label)
                .unwrap_or_else(|| "?".into()),
        ),
        kv("ABI", a.abi.clone().unwrap_or_default()),
        kv("Device", a.device.clone().unwrap_or_default()),
        kv("System image tag", a.tag.clone().unwrap_or_default()),
        kv("Play Store", if a.play_store { "Yes" } else { "No" }.into()),
        kv("ARM アプリ", arm_text),
        kv(
            "Bluetooth",
            match (profile.bluetooth.enabled, profile.bluetooth.usb_index) {
                (true, Some(i)) => format!("ブリッジを使う（usb:{i}）"),
                _ => "使わない".into(),
            },
        ),
        kv("Size on disk", format_size(a.disk_size)),
        kv("Location", a.dir.display().to_string()),
        kv(
            "Status",
            v.running_serial.clone().unwrap_or_else(|| "停止中".into()),
        ),
    ]));
    win.set_config(model(
        a.config.iter().map(|(k, v)| kv(k, v.clone())).collect(),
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
    s.details = Some(win);
}

fn open_edit(st: &Shared, name: &str) {
    let mut s = st.borrow_mut();
    let Some(v) = s.avd(name) else { return };
    let fields = fields_from(&v.avd.config);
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
        let st = st.clone();
        move || {
            if let Some(e) = st.borrow_mut().edit.take() {
                st.borrow()
                    .send(Cmd::UpdateConfig(e.name.clone(), fields_to_map(&e.fields)));
                let _ = e.win.hide();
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
    s.edit = Some(EditCtx {
        win,
        name: name.to_string(),
        fields,
    });
}

fn show_prompt(
    st: &Shared,
    heading: &str,
    message: &str,
    input: Option<&str>,
    ok: &str,
    danger: bool,
    on_ok: impl Fn(String) + 'static,
) {
    let win = PromptDialog::new().expect("dialog");
    win.set_heading(ss(heading));
    win.set_message(ss(message));
    win.set_has_input(input.is_some());
    win.set_input(ss(input.unwrap_or("")));
    win.set_ok_text(ss(ok));
    win.set_danger(danger);
    win.on_accepted({
        let st = st.clone();
        move |text| {
            on_ok(text.to_string());
            if let Some(w) = st.borrow_mut().prompt.take() {
                let _ = w.hide();
            }
        }
    });
    win.on_cancelled({
        let st = st.clone();
        move || {
            if let Some(w) = st.borrow_mut().prompt.take() {
                let _ = w.hide();
            }
        }
    });
    let _ = win.show();
    st.borrow_mut().prompt = Some(win);
}

fn open_duplicate(_ui: &MainWindow, st: &Shared, name: &str) {
    let src = name.to_string();
    let st2 = st.clone();
    show_prompt(
        st,
        "AVD を複製",
        &format!("複製元: {name}\n新しい名前（英数字 . _ -）"),
        Some(&format!("{name}_copy")),
        "複製",
        false,
        move |dst| {
            st2.borrow()
                .send(Cmd::Duplicate(src.clone(), dst.trim().to_string()));
        },
    );
}

fn open_delete(_ui: &MainWindow, st: &Shared, name: &str) {
    let n = name.to_string();
    let st2 = st.clone();
    show_prompt(
        st,
        "削除の確認",
        &format!("{name} を削除します。元に戻せません。"),
        None,
        "削除",
        true,
        move |_| {
            st2.borrow().send(Cmd::Delete(n.clone()));
        },
    );
}

fn open_snapshots(st: &Shared, name: &str) {
    let win = SnapshotsDialog::new().expect("dialog");
    win.set_heading(ss(format!("Snapshots: {name}")));
    win.on_boot({
        let (st, name) = (st.clone(), name.to_string());
        move |snap| {
            launch_avd(
                &st,
                &name,
                LaunchOptions {
                    snapshot: Some(snap.to_string()),
                    ..Default::default()
                },
            )
        }
    });
    win.on_remove({
        let (st, name) = (st.clone(), name.to_string());
        move |snap| {
            st.borrow()
                .send(Cmd::DeleteSnapshot(name.clone(), snap.to_string()))
        }
    });
    win.on_dismiss({
        let st = st.clone();
        move || {
            if let Some(c) = st.borrow_mut().snaps.take() {
                let _ = c.win.hide();
            }
        }
    });
    let _ = win.show();
    st.borrow_mut().snaps = Some(SnapCtx {
        win,
        name: name.to_string(),
    });
}

fn read_log_tail(st: &State, name: &str) -> String {
    let path = st.bridge.log_path(name);
    match std::fs::read_to_string(&path) {
        Ok(t) => {
            let lines: Vec<&str> = t.lines().collect();
            lines[lines.len().saturating_sub(300)..].join("\n")
        }
        Err(_) => "（ログがありません。devman から起動すると記録されます）".into(),
    }
}

/// Create / update / close the download popup from the job list.
fn sync_downloads(st: &Shared) {
    let (rows, all_finished, any_failed) = {
        let s = st.borrow();
        let rows: Vec<JobRow> = s
            .jobs
            .iter()
            .map(|j| JobRow {
                name: ss(&j.name),
                status: ss(&j.status),
                progress: j.pct,
                failed: j.failed,
                finished: j.finished,
            })
            .collect();
        (
            rows,
            s.jobs.iter().all(|j| j.finished || j.failed),
            s.jobs.iter().any(|j| j.failed),
        )
    };
    // Everything finished successfully: close quietly.
    if all_finished && !any_failed {
        let mut s = st.borrow_mut();
        s.jobs.clear();
        if let Some(w) = s.download.take() {
            let _ = w.hide();
        }
        return;
    }
    let mut s = st.borrow_mut();
    if s.download.is_none() {
        let w = DownloadDialog::new().expect("dialog");
        w.on_dismiss({
            let st = st.clone();
            move || {
                let mut s = st.borrow_mut();
                s.jobs.retain(|j| !(j.finished || j.failed));
                if let Some(w) = s.download.take() {
                    let _ = w.hide();
                }
            }
        });
        let _ = w.show();
        s.download = Some(w);
    }
    if let Some(w) = &s.download {
        w.set_jobs(model(rows));
        w.set_all_finished(all_finished);
    }
}

fn open_log(st: &Shared, name: &str) {
    let win = LogDialog::new().expect("dialog");
    win.set_heading(ss(format!("Logs: {name}")));
    win.set_text(ss(read_log_tail(&st.borrow(), name)));
    win.on_reload({
        let (st, name, weak) = (st.clone(), name.to_string(), win.as_weak());
        move || {
            if let Some(w) = weak.upgrade() {
                w.set_text(ss(read_log_tail(&st.borrow(), &name)));
            }
        }
    });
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

// -------------------------------------------------------------------- settings

/// Files written while logging is on.
fn log_files(st: &State) -> Vec<PathBuf> {
    let mut v = vec![st.bridge.log_dir.join("sdkmanager-list.log")];
    if let Some(f) = &st.log_file {
        v.push(f.clone());
        v.push(f.with_extension("log.1"));
    }
    v
}

/// `"20"` → 20; empty means unlimited (0).
fn parse_limit(text: &str) -> Option<u64> {
    let t = text.trim();
    if t.is_empty() {
        Some(0)
    } else {
        t.parse().ok()
    }
}

fn open_settings(st: &Shared) {
    if let Some(w) = &st.borrow().settings_win {
        let _ = w.show();
        return;
    }
    let win = SettingsDialog::new().expect("dialog");
    {
        let s = st.borrow();
        win.set_log_enabled(s.settings.log_enabled);
        win.set_log_forced(s.log_forced);
        win.set_log_path(ss(s
            .log_file
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default()));
        win.set_limit_text(ss(s.settings.disk_limit_gib.to_string()));
        win.set_qemu_path(ss(&s.settings.qemu_path));
        win.set_scrcpy_path(ss(&s.settings.scrcpy_path));
        win.set_distro(ss(&s.settings.container_distro));
        win.set_counted_paths(ss(s
            .bridge
            .counted_dirs()
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("\n")));
    }
    win.on_save({
        let (st, weak) = (st.clone(), win.as_weak());
        move || {
            let Some(w) = weak.upgrade() else { return };
            let Some(limit) = parse_limit(&w.get_limit_text()) else {
                w.set_error(ss(
                    "容量上限は GB 単位の整数で入力してください（0 または空欄で無制限）",
                ));
                return;
            };
            let distro = w.get_distro().trim().to_string();
            if !backends::valid_distro(&distro) {
                w.set_error(ss(
                    "WSL のディストリビューション名には英数字と . _ - だけを使ってください",
                ));
                return;
            }
            let mut s = st.borrow_mut();
            let new = Settings {
                log_enabled: w.get_log_enabled(),
                disk_limit_gib: limit,
                qemu_path: w.get_qemu_path().trim().to_string(),
                scrcpy_path: w.get_scrcpy_path().trim().to_string(),
                container_distro: distro,
                ..s.settings.clone()
            };
            if let Some(path) = &s.settings_path {
                if let Err(e) = new.save(path) {
                    w.set_error(ss(format!("設定を保存できません: {e}")));
                    return;
                }
            }
            s.settings = new;
            s.apply_settings();
            let _ = w.hide();
            s.settings_win = None;
            // QEMU / scrcpy / WSL settings change what the host checks find.
            s.send_ext(ExtCmd::HostChecks);
        }
    });
    win.on_delete_logs({
        let (st, weak) = (st.clone(), win.as_weak());
        move || {
            let Some(w) = weak.upgrade() else { return };
            let mut failed = vec![];
            for f in log_files(&st.borrow()) {
                match std::fs::remove_file(&f) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => failed.push(format!("{}: {e}", f.display())),
                }
            }
            if failed.is_empty() {
                w.set_error(ss(""));
                w.set_notice(ss("ログを削除しました"));
            } else {
                w.set_error(ss(format!("削除できませんでした: {}", failed.join(", "))));
            }
        }
    });
    win.on_cancel({
        let st = st.clone();
        move || {
            if let Some(w) = st.borrow_mut().settings_win.take() {
                let _ = w.hide();
            }
        }
    });
    win.set_usage(ss("計測中…"));
    let _ = win.show();
    st.borrow_mut().settings_win = Some(win);
    st.borrow().send(Cmd::MeasureDisk);
}

/// Text for the settings dialog: current SDK + AVD size against the limit.
fn usage_text(used: u64, limit: Option<u64>) -> String {
    match limit {
        Some(l) => format!("{} / {}", cfg::gib(used), cfg::gib(l)),
        None => format!("{}（無制限）", cfg::gib(used)),
    }
}

// ----------------------------------------------------------------------- setup

fn needs_sdk(st: &State) -> bool {
    let d = &st.bridge.diag;
    !d.sdk_exists || d.tools.iter().any(|t| t.path.is_none())
}

fn open_setup(_ui: &MainWindow, st: &Shared, force: bool) {
    let win = SetupDialog::new().expect("dialog");
    let (need_sdk, need_jdk, need_vc) = {
        let s = st.borrow();
        (
            force || needs_sdk(&s),
            force || s.java_missing,
            force && cfg!(windows) || s.vc_missing,
        )
    };
    win.set_destination(ss(st
        .borrow()
        .sdk_install_dir()
        .and_then(|p| p.parent().map(|p| p.display().to_string()))
        .unwrap_or_default()));
    win.set_loading(true);
    win.set_needs_sdk(need_sdk);
    win.set_needs_jdk(need_jdk);
    win.set_needs_vc(need_vc);
    if need_vc {
        win.set_vc_summary(ss("（Android SDK の adb / emulator に必要）"));
        win.set_vc_license(ss(installer::VCREDIST_NOTICE));
    }
    win.on_begin({
        let st = st.clone();
        move || {
            let mut s = st.borrow_mut();
            let (Some(sdk_root), Some(jdk_dir)) = (s.sdk_install_dir(), s.env.bundled_jdk_dir())
            else {
                return;
            };
            let runner = s.runner.clone();
            let tx = s.tx.clone();
            let size_limit = s.settings.disk_limit_bytes();
            let avd_home = s.bridge.avd_home.root.clone();
            if let Some(sc) = &mut s.setup {
                let Some((manifest, jdk, vc)) = sc.info.clone() else {
                    return;
                };
                // Each component's license must have been accepted individually.
                let ok = (manifest.is_none() || sc.win.get_sdk_accepted())
                    && (jdk.is_none() || sc.win.get_jdk_accepted())
                    && (vc.is_none() || sc.win.get_vc_accepted());
                if !ok {
                    return;
                }
                sc.win.set_running(true);
                sc.win.set_error(ss(""));
                worker::spawn_setup(
                    SetupJob {
                        runner,
                        manifest,
                        jdk,
                        vcredist: vc,
                        sdk_root,
                        jdk_dir,
                        size_limit,
                        avd_home,
                    },
                    tx,
                );
            }
        }
    });
    win.on_dismiss({
        let st = st.clone();
        move || {
            if let Some(c) = st.borrow_mut().setup.take() {
                let _ = c.win.hide();
            }
        }
    });
    let _ = win.show();
    st.borrow_mut().setup = Some(SetupCtx {
        win,
        info: None,
        log: vec![],
    });
    st.borrow().send(Cmd::FetchSetupInfo {
        need_sdk,
        need_jdk,
        need_vc,
    });
}

fn setup_info(
    st: &Shared,
    manifest: Option<Manifest>,
    jdk: Option<JdkPackage>,
    vc: Option<VcRedistPackage>,
) {
    let mut s = st.borrow_mut();
    let Some(sc) = &mut s.setup else { return };
    let mb = |n: u64| n as f64 / 1_048_576.0;
    sc.win.set_loading(false);
    sc.win.set_has_info(true);
    sc.win.set_needs_sdk(manifest.is_some());
    sc.win.set_needs_jdk(jdk.is_some());
    if let Some(m) = &manifest {
        sc.win.set_license(ss(&m.license_text));
        sc.win.set_sdk_summary(ss(format!(
            "Command-line Tools（約 {:.0} MB）、platform-tools、emulator を導入します",
            mb(m.cmdline_tools.size)
        )));
    }
    if let Some(j) = &jdk {
        sc.win.set_jdk_summary(ss(format!(
            "Eclipse Temurin（OpenJDK）{}（約 {:.0} MB）をデータフォルダの jdk に導入します",
            installer::JDK_VERSION,
            mb(j.size)
        )));
        sc.win.set_jdk_license(ss(installer::JDK_NOTICE));
    }
    sc.win.set_needs_vc(vc.is_some());
    if let Some(v) = &vc {
        sc.win.set_vc_summary(ss(format!(
            "{}（Android SDK の adb / emulator に必要）",
            v.version
        )));
    }
    sc.info = Some((manifest, jdk, vc));
}

// ---------------------------------------------------------------------- wizard

/// The list models are rebuilt on every click, which swallows the toolkit's own
/// double-click event, so detect it by hand: same row clicked twice quickly.
fn double_click(last: &mut Option<(i32, std::time::Instant)>, key: i32) -> bool {
    let now = std::time::Instant::now();
    let hit = matches!(last, Some((k, t)) if *k == key && now.duration_since(*t) < std::time::Duration::from_millis(500));
    *last = if hit { None } else { Some((key, now)) };
    hit
}

fn open_wizard(_ui: &MainWindow, st: &Shared) {
    let win = WizardDialog::new().expect("dialog");
    win.set_categories(model(
        FormFactor::ALL.iter().map(|f| ss(f.label())).collect(),
    ));
    macro_rules! on {
        ($setter:ident, ($($a:ident),*), $body:expr) => {{
            let st = st.clone();
            win.$setter(move |$($a),*| {
                let mut s = st.borrow_mut();
                if let Some(w) = &mut s.wizard {
                    $body(w);
                }
                wizard_refresh(&mut s);
            });
        }};
    }
    on!(on_category_changed, (i), |w: &mut WizardCtx| {
        w.category = i;
        w.device = None;
    });
    on!(on_search_changed, (t), |w: &mut WizardCtx| w.search =
        t.to_string());
    {
        let st = st.clone();
        win.on_select_def(move |i| {
            let mut s = st.borrow_mut();
            let mut dbl = false;
            if let Some(w) = &mut s.wizard {
                w.device = w.visible_defs.get(i as usize).copied();
                dbl = double_click(&mut w.last_click, i);
            }
            wizard_refresh(&mut s);
            let win = s.wizard.as_ref().map(|w| w.win.clone_strong());
            drop(s);
            if let (true, Some(win)) = (dbl, win) {
                win.invoke_next();
            }
        });
    }
    on!(on_image_tab_changed, (i), |w: &mut WizardCtx| {
        w.image_tab = i;
        w.image = None;
    });
    {
        let st = st.clone();
        win.on_select_image(move |i| {
            let mut s = st.borrow_mut();
            let pkg = s
                .wizard
                .as_ref()
                .and_then(|w| w.visible_images.get(i as usize).copied())
                .and_then(|idx| s.images.get(idx))
                .map(|im| im.package.clone());
            let mut dbl = false;
            if let Some(w) = &mut s.wizard {
                w.image = pkg;
                dbl = double_click(&mut w.last_click, 100000 + i);
            }
            wizard_refresh(&mut s);
            let win = s.wizard.as_ref().map(|w| w.win.clone_strong());
            drop(s);
            if let (true, Some(win)) = (dbl, win) {
                win.invoke_next();
            }
        });
    }
    {
        let st = st.clone();
        win.on_download_image(move |pkg| {
            st.borrow_mut().progress.clear();
            st.borrow().send(Cmd::InstallImage(pkg.to_string()));
        });
    }
    on!(on_name_edited, (t), |w: &mut WizardCtx| w.name =
        t.to_string());
    {
        let st = st.clone();
        win.on_field_edited(move |i, v| {
            if let Some(w) = &mut st.borrow_mut().wizard {
                if let Some(f) = w.fields.get_mut(i as usize) {
                    f.value = v.to_string();
                }
            }
        });
    }
    on!(on_previous, (), |w: &mut WizardCtx| w.step =
        (w.step - 1).max(0));
    backends::wire_wizard(&win, st);
    {
        let st = st.clone();
        win.on_next(move || {
            // An arm64 image cannot boot on this host: confirm before going on.
            if backends::confirm_unbootable(&st) {
                return;
            }
            let mut s = st.borrow_mut();
            let defs = s.defs.clone();
            let ram =
                devman_core::hostcheck::default_ram_mb(devman_core::hostcheck::physical_memory());
            let data_dir = s.data_dir.clone();
            if let Some(w) = &mut s.wizard {
                w.step += 1;
                if w.step == 1 && w.backend != Backend::AndroidEmulator {
                    backends::init_form(w, data_dir.as_deref());
                }
                if w.step == 2 {
                    w.image = None;
                    w.unbootable_ok = false;
                }
                if w.step == 3 {
                    let dev = w.device.and_then(|i| defs.get(i));
                    let api = w
                        .image
                        .as_deref()
                        .and_then(|p| p.split(';').nth(1))
                        .unwrap_or("")
                        .trim_start_matches("android-")
                        .to_string();
                    if w.name.is_empty() {
                        let base = dev.map(|d| d.id.clone()).unwrap_or_else(|| "device".into());
                        let name = format!("{base}_API_{api}");
                        // Device ids can contain spaces ("Nexus 6"); AVD names cannot.
                        w.name = name
                            .chars()
                            .map(|c| {
                                if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                                    c
                                } else {
                                    '_'
                                }
                            })
                            .collect();
                    }
                    if w.fields.is_empty() {
                        let mut defaults: BTreeMap<String, String> = WIZARD_DEFAULTS
                            .iter()
                            .map(|(k, v)| (k.to_string(), v.to_string()))
                            .collect();
                        // RAM by the host's memory (3 GB, or 4 GB with 16 GB or more).
                        defaults.insert("hw.ramSize".into(), ram.to_string());
                        w.fields = fields_from(&defaults);
                        w.fields_pushed = false;
                    }
                }
            }
            wizard_refresh(&mut s);
        });
    }
    {
        let st = st.clone();
        win.on_finish(move || {
            if st
                .borrow()
                .wizard
                .as_ref()
                .is_some_and(|w| w.backend != Backend::AndroidEmulator)
            {
                backends::finish_other(&st);
                return;
            }
            let mut s = st.borrow_mut();
            let defs = s.defs.clone();
            if let Some(w) = s.wizard.take() {
                let image = w.image.clone().unwrap_or_default();
                let install_image = !s.images.iter().any(|i| i.package == image && i.installed);
                let job = s.next_job;
                s.next_job += 1;
                s.send(Cmd::CreateAvd {
                    job,
                    name: w.name.trim().to_string(),
                    image,
                    install_image,
                    device: w
                        .device
                        .and_then(|i| defs.get(i))
                        .map(|d| d.id.clone())
                        .unwrap_or_default(),
                    extra: fields_to_map(&w.fields),
                });
                let _ = w.win.hide();
            }
        });
    }
    {
        let st = st.clone();
        win.on_cancel(move || {
            if let Some(w) = st.borrow_mut().wizard.take() {
                let _ = w.win.hide();
            }
        });
    }
    let _ = win.show();
    {
        let mut s = st.borrow_mut();
        let backend = Backend::from_key(&s.settings.last_backend)
            .filter(|b| backends::backend_usable(&s, *b))
            .unwrap_or_default();
        s.wizard = Some(WizardCtx {
            win,
            step: 0,
            backend,
            form: vec![],
            form_pushed: false,
            form_error: String::new(),
            unbootable_ok: false,
            category: 0,
            search: String::new(),
            device: None,
            image_tab: 0,
            image: None,
            name: String::new(),
            fields: vec![],
            fields_pushed: false,
            visible_defs: vec![],
            visible_images: vec![],
            last_click: None,
        });
        wizard_refresh(&mut s);
    }
    st.borrow().send(Cmd::LoadWizardData);
    request_host_checks(st);
}

/// Push wizard state (filtered lists, flags) into the dialog.
fn wizard_refresh(s: &mut State) {
    let avail = &backends::Avail::of(s);
    let State {
        wizard,
        defs,
        images,
        progress,
        defs_loaded,
        images_loaded,
        ..
    } = s;
    let (defs_loaded, images_loaded) = (*defs_loaded, *images_loaded);
    let Some(w) = wizard else { return };
    let category = FormFactor::ALL
        .get(w.category.max(0) as usize)
        .copied()
        .unwrap_or_default();
    let q = w.search.to_lowercase();

    w.visible_defs = defs
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            d.form_factor() == category && (q.is_empty() || d.name.to_lowercase().contains(&q))
        })
        .map(|(i, _)| i)
        .collect();
    w.win.set_defs(model(
        w.visible_defs
            .iter()
            .map(|&i| DefRow {
                name: ss(&defs[i].name),
                oem: ss(&defs[i].oem),
                selected: w.device == Some(i),
            })
            .collect(),
    ));
    w.win.set_defs_note(ss(if !defs_loaded {
        "デバイス定義を読み込み中…（avdmanager と Java が必要です）"
    } else if w.visible_defs.is_empty() {
        "該当するデバイス定義がありません"
    } else {
        ""
    }));

    let form = w
        .device
        .and_then(|i| defs.get(i))
        .map(|d| d.form_factor())
        .unwrap_or(FormFactor::Phone);
    let mut vis: Vec<usize> = if w.image_tab == 0 {
        devman_core::armcompat::arm_images(images, form)
    } else if w.image_tab == 1 {
        devman_core::bridge::recommended_images(images, form, host_abi())
    } else {
        let mut v: Vec<usize> = images
            .iter()
            .enumerate()
            .filter(|(_, i)| i.suits(form))
            .filter(|(_, i)| {
                if w.image_tab == 2 {
                    i.abi.starts_with("x86")
                } else {
                    !i.abi.starts_with("x86")
                }
            })
            .map(|(idx, _)| idx)
            .collect();
        v.sort_by_key(|&idx| std::cmp::Reverse(images[idx].api_sort_key()));
        v
    };
    if w.image_tab >= 2 {
        vis.dedup();
    }
    w.visible_images = vis;
    let shown: Vec<&SystemImage> = w.visible_images.iter().map(|&i| &images[i]).collect();
    w.win
        .set_images(model(image_rows(&shown, w.image.as_deref())));
    w.win.set_images_note(ss(if !images_loaded {
        "システムイメージ一覧を読み込み中…（sdkmanager と Java が必要です）".to_string()
    } else if images.is_empty() {
        "システムイメージが見つかりませんでした（ネットワークや sdkmanager の出力を確認してください）".to_string()
    } else if w.visible_images.is_empty() && w.image_tab == 0 {
        "ARM アプリに対応する x86_64 の Google APIs / Google Play イメージ（API 30 以上）が一覧にありません".to_string()
    } else if w.visible_images.is_empty() {
        format!("このタブに該当するイメージがありません（全 {} 件。他のタブを確認してください）", images.len())
    } else {
        String::new()
    }));
    w.win.set_progress_text(ss(progress.as_str()));

    w.win.set_step(w.step);
    w.win.set_category(w.category);
    w.win.set_image_tab(w.image_tab);
    w.win.set_name(ss(&w.name));
    w.win.set_hardware(ss(w
        .device
        .and_then(|i| defs.get(i))
        .map(|d| d.name.as_str())
        .unwrap_or("-")));
    w.win.set_image_label(ss(w.image.as_deref().unwrap_or("-")));
    // Replacing the model while the user types would reset the inputs, so push once.
    if w.step == 3 && !w.fields_pushed {
        w.win.set_fields(fields_model(&w.fields));
        w.fields_pushed = true;
    }
    let selected = w
        .image
        .as_deref()
        .and_then(|p| images.iter().find(|i| i.package == p));
    w.win.set_image_warning(ss(
        match selected {
            Some(i) if devman_core::armcompat::arm64_unbootable_on_x86(i, host_abi()) => {
                "このイメージは arm64 です。x86_64 のホストでは起動できません（ARM アプリには「ARM アプリ対応」タブの x86_64 イメージを使ってください）"
            }
            _ => "",
        },
    ));
    w.win.set_backend(w.backend.index());
    w.win.set_cards(model(backends::cards(avail)));
    backends::refresh_form(w);
    w.win.set_can_next(match (w.step, w.backend) {
        (0, b) => avail.usable(b),
        (1, Backend::AndroidEmulator) => w.device.is_some(),
        (2, _) => w.image.is_some(),
        (3, _) => !w.name.trim().is_empty(),
        _ => backends::form_ready(w),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use devman_core::Avd;

    fn setup() -> (MainWindow, Shared, std::sync::mpsc::Receiver<Event>) {
        i_slint_backend_testing::init_no_event_loop();
        let dir = std::env::temp_dir().join(format!("devman-ui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let env = Env::for_test(&[("ANDROID_AVD_HOME", dir.to_str().unwrap())], None, None)
            .with_bundled_sdk(dir.join("sdk"));
        let diag = Diagnostics::detect_for(Some(&dir), &env, false);
        let runner = Arc::new(SystemRunner::default());
        let bridge = Arc::new(SdkBridge::new(diag, dir.join("logs"), runner.clone()));
        let (tx, rx) = std::sync::mpsc::channel();
        let ui = MainWindow::new().unwrap();
        let st = Rc::new(RefCell::new(State::new(bridge, runner, env, tx)));
        wire(&ui, &st);
        sync_diagnostics(&ui, &st.borrow());
        (ui, st, rx)
    }

    fn sample_avd(name: &str, tag: &str) -> VirtualDevice {
        let sysdir = format!("system-images/android-34/{tag}/x86_64/");
        let cfg: BTreeMap<String, String> = [
            ("hw.ramSize", "2048"),
            ("hw.lcd.width", "1080"),
            ("hw.lcd.height", "2400"),
            ("abi.type", "x86_64"),
            ("tag.id", tag),
            ("image.sysdir.1", &sysdir),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        VirtualDevice::new(
            Avd::from_parts(name, std::env::temp_dir(), &BTreeMap::new(), cfg),
            None,
        )
    }

    #[test]
    fn settings_dialog_saves_and_applies() {
        let (ui, st, _rx) = setup();
        let dir = std::env::temp_dir().join(format!("devman-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(Settings::FILE_NAME);
        let log = dir.join("logs").join("devman.log");
        st.borrow_mut()
            .configure(Settings::default(), Some(path.clone()), log.clone(), false);
        assert_eq!(st.borrow().bridge.size_limit(), Some(60 << 30));

        open_settings(&st);
        let w = st.borrow().settings_win.as_ref().unwrap().clone_strong();
        assert!(!w.get_log_enabled());
        assert_eq!(w.get_limit_text(), "60");
        // Both the SDK and the AVD folder are listed.
        let avd_home = st.borrow().bridge.avd_home.root.display().to_string();
        assert!(w.get_counted_paths().contains(&avd_home));
        handle_event(
            &ui,
            &st,
            Event::DiskUsage(vec![("/x/sdk".into(), 1 << 29), ("/y/avd".into(), 1 << 29)]),
        );
        assert_eq!(w.get_usage(), "1.0 GB / 60.0 GB（sdk 0.5 GB、avd 0.5 GB）");

        // Invalid input is refused and nothing is written.
        w.set_limit_text("abc".into());
        w.invoke_save();
        assert!(!w.get_error().is_empty() && !path.exists());

        w.set_log_enabled(true);
        w.set_limit_text("5".into());
        w.invoke_save();
        assert!(st.borrow().settings_win.is_none());
        let saved = Settings::load(&path);
        assert!(saved.log_enabled && saved.disk_limit_gib == 5);
        assert_eq!(st.borrow().bridge.size_limit(), Some(5 << 30));

        // Saved logs can be removed from the dialog.
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, "x").unwrap();
        open_settings(&st);
        let w = st.borrow().settings_win.as_ref().unwrap().clone_strong();
        w.invoke_delete_logs();
        assert!(!log.exists() && w.get_error().is_empty());
        w.invoke_cancel();
        assert!(st.borrow().settings_win.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn double_click_detection() {
        let mut last = None;
        assert!(!double_click(&mut last, 3));
        assert!(double_click(&mut last, 3));
        assert!(!double_click(&mut last, 3));
        assert!(!double_click(&mut last, 4));
    }

    #[test]
    fn lists_filter_and_dialogs() {
        let (ui, st, _rx) = setup();
        assert!(ui.get_setup_needed());
        handle_event(
            &ui,
            &st,
            Event::Refreshed {
                virtuals: vec![
                    sample_avd("Pixel_7", "google_apis"),
                    sample_avd("TV_1", "android-tv"),
                ],
                physical: vec![AdbDevice {
                    serial: "R5:5555".into(),
                    state: DeviceState::Device,
                    raw_state: "device".into(),
                    model: Some("SM".into()),
                    product: None,
                    device: None,
                    transport_id: None,
                }],
                adb_error: None,
            },
        );
        use slint::Model;
        assert_eq!(ui.get_vms().row_count(), 2);
        assert_eq!(ui.get_phys().row_count(), 1);
        ui.invoke_search_changed("tv".into());
        assert_eq!(ui.get_vms().row_count(), 1);
        ui.invoke_search_changed("".into());
        ui.invoke_filter_changed(1); // Phone
        assert_eq!(ui.get_vms().row_count(), 1);

        ui.invoke_more("avd:Pixel_7".into(), "details".into());
        assert!(st.borrow().details.is_some());
        ui.invoke_more("avd:Pixel_7".into(), "edit".into());
        assert!(st.borrow().edit.is_some());
        ui.invoke_more("avd:Pixel_7".into(), "duplicate".into());
        ui.invoke_more("avd:Pixel_7".into(), "delete".into());
        ui.invoke_more("avd:Pixel_7".into(), "snapshots".into());
        ui.invoke_more("avd:Pixel_7".into(), "logs".into());
        assert!(st.borrow().log.is_some());
        ui.invoke_more("avd:Pixel_7".into(), "features".into());
        assert!(st.borrow().features.is_some());
        ui.invoke_more("avd:Pixel_7".into(), "bluetooth".into());
        assert!(st.borrow().bt_win.is_some());
        // Unknown keys are ignored.
        ui.invoke_more("Pixel_7".into(), "details".into());
    }

    #[test]
    fn wizard_flow_and_setup_dialog() {
        let (ui, st, rx) = setup();
        ui.invoke_create_device();
        handle_event(
            &ui,
            &st,
            Event::Defs(vec![DeviceDefinition {
                id: "pixel_7".into(),
                name: "Pixel 7".into(),
                oem: "Google".into(),
                tag: String::new(),
            }]),
        );
        handle_event(
            &ui,
            &st,
            Event::Images(vec![SystemImage {
                package: "system-images;android-34;google_apis;x86_64".into(),
                api: "34".into(),
                tag: "google_apis".into(),
                abi: "x86_64".into(),
                description: String::new(),
                installed: true,
            }]),
        );
        // Clone the handle: callbacks borrow the shared state mutably.
        let win = st.borrow().wizard.as_ref().unwrap().win.clone_strong();
        use slint::Model;
        // Step 0: the method; the AVD card is chosen by default.
        assert_eq!(win.get_step(), 0);
        assert_eq!(win.get_cards().row_count(), 3);
        assert_eq!(win.get_backend(), 0);
        win.invoke_select_backend(0);
        win.invoke_next();
        assert_eq!(win.get_step(), 1);
        assert_eq!(win.get_defs().row_count(), 1);
        assert!(!win.get_can_next());
        win.invoke_select_def(0);
        assert!(win.get_can_next());
        win.invoke_next();
        assert_eq!(win.get_step(), 2);
        // The ARM tab lists the x86_64 Google APIs image (API 30+).
        assert_eq!(win.get_image_tab(), 0);
        assert_eq!(win.get_images().row_count(), 1);
        assert!(win.get_images().row_data(0).unwrap().arm.contains('?'));
        win.invoke_select_image(0);
        assert!(win.get_can_next());
        win.invoke_next();
        assert_eq!(win.get_step(), 3);
        assert_eq!(win.get_name(), "pixel_7_API_34");
        // RAM from the host's memory, not a fixed 2 GB.
        let ram = st.borrow().wizard.as_ref().unwrap().fields[0].value.clone();
        assert!(ram == "3072" || ram == "4096", "{ram}");
        win.invoke_finish();
        assert!(st.borrow().wizard.is_none());
        drop(rx);

        ui.invoke_open_setup();
        let manifest = Manifest {
            license_text: "license".into(),
            cmdline_tools: installer::Archive {
                url: "u".into(),
                size: 10 << 20,
                sha1: "s".into(),
            },
        };
        handle_event(
            &ui,
            &st,
            Event::SetupInfo {
                manifest: Some(manifest),
                jdk: None,
                vc: None,
            },
        );
        let s = st.borrow();
        let sc = s.setup.as_ref().unwrap();
        assert!(sc.win.get_has_info());
        assert!(
            !sc.win.get_sdk_accepted(),
            "SDK license must be accepted explicitly"
        );
        // "Accept all" ticks only the components that are shown.
        sc.win.invoke_accept_all();
        assert!(sc.win.get_sdk_accepted());
        assert!(!sc.win.get_jdk_accepted() && !sc.win.get_vc_accepted());
        sc.win.set_sdk_accepted(false);
        let win = sc.win.clone_strong();
        drop(s);

        // The outcome is shown in the fixed area, not only at the end of the log.
        handle_event(
            &ui,
            &st,
            Event::SetupLog("platform-tools をインストール中…".into()),
        );
        handle_event(&ui, &st, Event::SetupDone(Err("boom".into())));
        assert_eq!(win.get_error(), "boom");
        assert!(!win.get_done());
        win.set_error("".into());
        handle_event(&ui, &st, Event::SetupDone(Ok(())));
        assert!(win.get_done() && !win.get_running());
        assert!(win.get_result().starts_with("セットアップが完了しました。"));
        assert!(win.get_log().ends_with(win.get_result().as_str()));
    }

    fn sample_container(name: &str, port: u16, translation: bool) -> ContainerVm {
        ContainerVm {
            name: name.into(),
            id: "00ff".into(),
            distro: "Ubuntu".into(),
            engine: "E".into(),
            image: "devman/redroid-arm:36-7".into(),
            port,
            width: 1080,
            height: 1920,
            dpi: 420,
            memory_mb: 0,
            translation,
            binfmt: false,
            props: vec![],
        }
    }

    #[test]
    fn backends_share_names_and_filter() {
        let (ui, st, _rx) = setup();
        handle_event(
            &ui,
            &st,
            Event::Refreshed {
                virtuals: vec![
                    sample_avd("Pixel", "google_apis"),
                    sample_avd("Plain", "default"),
                ],
                physical: vec![
                    AdbDevice {
                        serial: "127.0.0.1:5601".into(),
                        state: DeviceState::Device,
                        raw_state: "device".into(),
                        model: None,
                        product: None,
                        device: None,
                        transport_id: None,
                    },
                    AdbDevice {
                        serial: "R5:5555".into(),
                        state: DeviceState::Device,
                        raw_state: "device".into(),
                        model: None,
                        product: None,
                        device: None,
                        transport_id: None,
                    },
                ],
                adb_error: None,
            },
        );
        handle_event(
            &ui,
            &st,
            Event::Others {
                qemu: vec![],
                containers: vec![(sample_container("Pixel", 5601, true), Some(true))],
                error: None,
            },
        );
        use slint::Model;
        let rows: Vec<VmRow> = ui.get_vms().iter().collect();
        assert_eq!(rows.len(), 3);
        // Same name, different backends: different keys and badges.
        let pixel: Vec<&VmRow> = rows.iter().filter(|r| r.name == "Pixel").collect();
        assert_eq!(pixel.len(), 2);
        assert_ne!(pixel[0].key, pixel[1].key);
        let ctr = rows.iter().find(|r| r.key == "container:Pixel").unwrap();
        assert_eq!(ctr.backend, 2);
        assert!(ctr.running);
        assert_eq!(ctr.arm_label, "ARM64 ? 未確認");
        let avd = rows.iter().find(|r| r.key == "avd:Pixel").unwrap();
        assert_eq!(avd.backend, 0);
        assert_eq!(avd.arm, ArmSupport::LikelyTranslated.code());
        assert_eq!(
            parse_key(&avd.key),
            Some(VmKey::new(Backend::AndroidEmulator, "Pixel"))
        );
        // The container's adb serial is not a physical device.
        let phys: Vec<PhysRow> = ui.get_phys().iter().collect();
        assert_eq!(phys.len(), 1);
        assert_eq!(phys[0].serial, "R5:5555");

        ui.invoke_backend_filter_changed(3); // containers
        assert_eq!(ui.get_vms().row_count(), 1);
        ui.invoke_backend_filter_changed(0);
        ui.invoke_arm_only_changed(true);
        // The plain AOSP image runs no arm64 apps.
        assert_eq!(ui.get_vms().row_count(), 2);
        ui.invoke_arm_only_changed(false);

        // A checked result updates the badge; a stale one is ignored.
        let key = VmKey::new(Backend::Container, "Pixel");
        let old = st.borrow_mut().arm_generation(&key);
        let new = st.borrow_mut().arm_generation(&key);
        handle_event(
            &ui,
            &st,
            Event::ArmChecked {
                key: key.clone(),
                gen: old,
                support: ArmSupport::None,
            },
        );
        assert!(!st.borrow().ctr_arm.contains_key("Pixel"));
        handle_event(
            &ui,
            &st,
            Event::ArmChecked {
                key,
                gen: new,
                support: ArmSupport::Translated {
                    bridge: "libndk_translation.so".into(),
                },
            },
        );
        let ctr = ui
            .get_vms()
            .iter()
            .find(|r| r.key == "container:Pixel")
            .unwrap();
        assert_eq!(ctr.arm_label, "ARM64 ✓ 変換");

        // Container menu actions open their windows.
        ui.invoke_more("container:Pixel".into(), "details".into());
        assert!(st
            .borrow()
            .details
            .as_ref()
            .unwrap()
            .get_heading()
            .contains("Pixel"));
        handle_event(&ui, &st, Event::CtrSize("Pixel".into(), "2.1GB".into()));
        let d = st.borrow().details.as_ref().unwrap().get_summary();
        assert!(d.iter().any(|kv| kv.v == "2.1GB"));
        ui.invoke_more("container:Pixel".into(), "features".into());
        assert_eq!(st.borrow().features.as_ref().unwrap().win.get_backend(), 2);
        assert!(st.borrow().features.as_ref().unwrap().win.get_running());
        let d = st.borrow().details.as_ref().unwrap().clone_strong();
        assert_eq!(
            (d.get_backend(), d.get_arm_label().as_str()),
            (2, "ARM64 ✓ 変換")
        );

        // Container edit: only resolution, DPI and memory; invalid values are reported.
        ui.invoke_more("container:Pixel".into(), "edit".into());
        let e = st.borrow().edit.as_ref().unwrap().win.clone_strong();
        assert_eq!(e.get_fields().row_count(), 4);
        e.invoke_field_edited(0, "10".into());
        e.invoke_save();
        assert!(e.get_heading().contains("幅"), "{}", e.get_heading());
        assert!(st.borrow().edit.is_some());
        e.invoke_cancel();

        // QEMU rows: accel in the subtitle, edit dialog.
        handle_event(
            &ui,
            &st,
            Event::Others {
                qemu: vec![(
                    devman_core::qemu::QemuVm {
                        name: "vm1".into(),
                        arch: devman_core::qemu::Arch::Aarch64,
                        memory_mb: 4096,
                        cpus: 4,
                        disk: devman_core::qemu::Disk::Managed,
                        iso: None,
                        adb_port: Some(5655),
                        dir: std::env::temp_dir(),
                    },
                    false,
                )],
                containers: vec![],
                error: None,
            },
        );
        let q = ui.get_vms().iter().find(|r| r.key == "qemu:vm1").unwrap();
        assert!(q.subtitle.starts_with("TCG"), "{}", q.subtitle);
        assert_eq!(q.arm_label, "");
        ui.invoke_more("qemu:vm1".into(), "edit".into());
        assert_eq!(
            st.borrow()
                .edit
                .as_ref()
                .unwrap()
                .win
                .get_fields()
                .row_count(),
            4
        );
    }

    #[test]
    fn wizard_method_cards_and_container_form() {
        let (ui, st, _rx) = setup();
        ui.invoke_create_device();
        let win = st.borrow().wizard.as_ref().unwrap().win.clone_strong();
        use slint::Model;
        handle_event(
            &ui,
            &st,
            Event::HostInfo {
                lines: vec!["コンテナ: test".into()],
                accel: true,
                qemu: Availability::NeedsSetup(vec!["QEMU".into()]),
                container: Availability::Unsupported("no".into()),
            },
        );
        assert!(ui.get_diag_text().contains("コンテナ: test"));
        let cards: Vec<MethodCard> = win.get_cards().iter().collect();
        assert_eq!(cards[1].status, 1);
        assert_eq!(cards[2].status, 2);
        // Unusable backends cannot be chosen.
        win.invoke_select_backend(2);
        assert_eq!(win.get_backend(), 0);
        win.invoke_select_backend(1);
        assert_eq!(win.get_backend(), 0);

        handle_event(
            &ui,
            &st,
            Event::HostInfo {
                lines: vec![],
                accel: true,
                qemu: Availability::Ready,
                container: Availability::Ready,
            },
        );
        win.invoke_select_backend(2);
        assert_eq!(win.get_backend(), 2);
        assert_eq!(st.borrow().settings.last_backend, "container");
        assert!(win.get_can_next());
        // A second click on the same card goes on, like the other lists.
        win.invoke_select_backend(2);
        assert_eq!(win.get_step(), 1);
        assert_eq!(win.get_last_step(), 1);
        assert!(win.get_form_fields().row_count() >= 8);
        // Translation is on by default: privileged + license consent needed.
        assert!(win.get_needs_license() && !win.get_needs_binfmt());
        assert!(!win.get_can_next());
        win.set_consent_privileged(true);
        win.invoke_consent_changed();
        assert!(!win.get_can_next());
        win.set_consent_license(true);
        win.invoke_consent_changed();
        assert!(win.get_can_next());
        // binfmt_misc needs its own consent.
        win.invoke_form_edited(2, "する".into());
        assert!(win.get_needs_binfmt() && !win.get_can_next());
        win.invoke_form_edited(2, "しない".into());
        // Invalid values keep the wizard open with a message.
        win.invoke_form_edited(0, "bad name".into());
        win.invoke_finish();
        assert!(st.borrow().wizard.is_some());
        assert!(!win.get_form_error().is_empty());

        // QEMU: a missing ISO is reported.
        win.invoke_previous();
        win.invoke_select_backend(1);
        win.invoke_next();
        assert_eq!(win.get_backend(), 1);
        win.invoke_form_edited(6, "/no/such.iso".into());
        win.invoke_finish();
        assert!(win.get_form_error().contains("ISO"));
    }

    #[test]
    fn setup_creates_missing_avd_home() {
        i_slint_backend_testing::init_no_event_loop();
        let dir = std::env::temp_dir().join(format!("devman-avdhome-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let avd_home = dir.join("avd");
        let env = Env::for_test(
            &[("ANDROID_AVD_HOME", avd_home.to_str().unwrap())],
            None,
            None,
        )
        .with_bundled_sdk(dir.join("sdk"));
        let diag = Diagnostics::detect_for(Some(&dir), &env, false);
        assert!(!diag.avd_home_exists);
        let runner = Arc::new(SystemRunner::default());
        let bridge = Arc::new(SdkBridge::new(diag, dir.join("logs"), runner.clone()));
        let (tx, _rx) = std::sync::mpsc::channel();
        let ui = MainWindow::new().unwrap();
        let st = Rc::new(RefCell::new(State::new(bridge, runner, env, tx)));
        wire(&ui, &st);
        open_setup(&ui, &st, false);
        handle_event(&ui, &st, Event::SetupDone(Ok(())));
        assert!(avd_home.is_dir());
        let result = st.borrow().setup.as_ref().unwrap().win.get_result();
        assert!(!result.contains("AVD ホーム"), "{result}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Renders the windows with the software renderer to PNG files for visual review.
/// Run: SNAP_DIR=/some/dir cargo test -p devman-ui snapshot -- --ignored
#[cfg(test)]
mod snapshot {
    use super::*;
    use devman_core::Avd;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    use slint::{PhysicalSize, Rgb8Pixel};

    thread_local! {
        static WINDOWS: RefCell<Vec<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(Vec::new()) };
    }

    struct P;
    impl Platform for P {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            WINDOWS.with(|l| l.borrow_mut().push(w.clone()));
            Ok(w)
        }
    }

    fn save(dir: &std::path::Path, name: &str, win: &Rc<MinimalSoftwareWindow>, w: u32, h: u32) {
        win.set_size(PhysicalSize::new(w, h));
        let mut buf = vec![Rgb8Pixel::new(255, 255, 255); (w * h) as usize];
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            win.draw_if_needed(|r| {
                r.render(&mut buf, w as usize);
            });
        }
        let mut raw = Vec::with_capacity(buf.len() * 3);
        for p in &buf {
            raw.extend_from_slice(&[p.r, p.g, p.b]);
        }
        let f = std::fs::File::create(dir.join(format!("{name}.png"))).unwrap();
        let mut enc = png::Encoder::new(f, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&raw).unwrap();
    }

    #[test]
    #[ignore]
    fn snapshot() {
        let dir = std::path::PathBuf::from(std::env::var("SNAP_DIR").expect("SNAP_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        slint::platform::set_platform(Box::new(P)).unwrap();
        let tmp = std::env::temp_dir().join(format!("devman-snap-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let env = Env::for_test(&[("ANDROID_AVD_HOME", tmp.to_str().unwrap())], None, None)
            .with_bundled_sdk(tmp.join("sdk"));
        let diag = Diagnostics::detect_for(Some(&tmp), &env, false);
        let runner = Arc::new(SystemRunner::default());
        let bridge = Arc::new(SdkBridge::new(diag, tmp.join("logs"), runner.clone()));
        let (tx, _rx) = std::sync::mpsc::channel();
        let ui = MainWindow::new().unwrap();
        let st = Rc::new(RefCell::new(State::new(bridge, runner, env, tx)));
        wire(&ui, &st);
        sync_diagnostics(&ui, &st.borrow());
        let cfg = |tag: &str, dev: &str| -> BTreeMap<String, String> {
            [
                ("hw.ramSize", "2048"),
                ("hw.lcd.width", "1080"),
                ("hw.lcd.height", "2400"),
                ("hw.lcd.density", "420"),
                ("abi.type", "x86_64"),
                ("tag.id", tag),
                ("hw.device.name", dev),
                (
                    "image.sysdir.1",
                    "system-images/android-34/google_apis/x86_64/",
                ),
            ]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
        };
        let mut a = Avd::from_parts(
            "Pixel_7_API_34",
            tmp.clone(),
            &BTreeMap::new(),
            cfg("google_apis_playstore", "pixel_7"),
        );
        a.disk_size = 3_400_000_000;
        let mut b = Avd::from_parts(
            "Pixel_Tablet_API_35",
            tmp.clone(),
            &BTreeMap::new(),
            cfg("google_apis", "pixel_tablet"),
        );
        b.disk_size = 2_100_000_000;
        handle_event(
            &ui,
            &st,
            Event::Refreshed {
                virtuals: vec![
                    VirtualDevice::new(a, Some("emulator-5554".into())),
                    VirtualDevice::new(b, None),
                ],
                physical: vec![],
                adb_error: None,
            },
        );
        handle_event(
            &ui,
            &st,
            Event::Others {
                qemu: vec![(
                    devman_core::qemu::QemuVm {
                        name: "arm64-guest".into(),
                        arch: devman_core::qemu::Arch::Aarch64,
                        memory_mb: 4096,
                        cpus: 4,
                        disk: devman_core::qemu::Disk::Managed,
                        iso: None,
                        adb_port: Some(5655),
                        dir: tmp.join("q"),
                    },
                    false,
                )],
                containers: vec![(
                    ContainerVm {
                        name: "redroid16_with_a_rather_long_name_for_layout".into(),
                        id: "00ff".into(),
                        distro: "Ubuntu".into(),
                        engine: "E".into(),
                        image: "devman/redroid-arm:36-7".into(),
                        port: 5601,
                        width: 1080,
                        height: 1920,
                        dpi: 420,
                        memory_mb: 4096,
                        translation: true,
                        binfmt: false,
                        props: vec![],
                    },
                    Some(true),
                )],
                error: None,
            },
        );
        ui.window().set_size(slint::LogicalSize::new(1100.0, 720.0));
        ui.show().unwrap();
        let wins = WINDOWS.with(|l| l.borrow().clone());
        save(&dir, "main-virtual", &wins[0], 1100, 720);
        // Minimum width: titles and badges must not overlap.
        ui.window().set_size(slint::LogicalSize::new(860.0, 600.0));
        save(&dir, "main-virtual-860", &wins[0], 860, 600);
        ui.window().set_size(slint::LogicalSize::new(1100.0, 720.0));

        handle_event(
            &ui,
            &st,
            Event::HostInfo {
                lines: vec![],
                accel: true,
                qemu: Availability::NeedsSetup(vec![
                    "QEMU をインストールし、設定でフォルダを指定してください".into(),
                ]),
                container: Availability::Unsupported("binder が使えません".into()),
            },
        );
        ui.invoke_create_device();
        let wins = WINDOWS.with(|l| l.borrow().clone());
        save(&dir, "wizard-0", wins.last().unwrap(), 920, 740);
        handle_event(
            &ui,
            &st,
            Event::Defs(vec![
                DeviceDefinition {
                    id: "pixel_7".into(),
                    name: "Pixel 7".into(),
                    oem: "Google".into(),
                    tag: String::new(),
                },
                DeviceDefinition {
                    id: "pixel_8".into(),
                    name: "Pixel 8 Pro".into(),
                    oem: "Google".into(),
                    tag: String::new(),
                },
            ]),
        );
        let wiz = st.borrow().wizard.as_ref().unwrap().win.clone_strong();
        wiz.invoke_next();
        wiz.invoke_select_def(0);
        let wins = WINDOWS.with(|l| l.borrow().clone());
        save(&dir, "wizard-1", wins.last().unwrap(), 920, 740);
        let img = |api: &str, tag: &str, abi: &str, installed: bool| SystemImage {
            package: format!("system-images;android-{api};{tag};{abi}"),
            api: api.into(),
            tag: tag.into(),
            abi: abi.into(),
            description: String::new(),
            installed,
        };
        handle_event(
            &ui,
            &st,
            Event::Images(vec![
                img("36", "google_apis_playstore", "x86_64", true),
                img("36", "google_apis", "x86_64", false),
                img("36", "google_apis_ps16k", "x86_64", false),
                img("35", "google_apis", "x86_64", false),
                img("36", "google_apis", "arm64-v8a", false),
            ]),
        );
        wiz.invoke_next();
        wiz.invoke_select_image(0);
        save(&dir, "wizard-2-arm", wins.last().unwrap(), 920, 740);
        wiz.invoke_cancel();

        handle_event(
            &ui,
            &st,
            Event::HostInfo {
                lines: vec![],
                accel: true,
                qemu: Availability::Ready,
                container: Availability::Ready,
            },
        );
        ui.invoke_create_device();
        let wiz = st.borrow().wizard.as_ref().unwrap().win.clone_strong();
        wiz.invoke_select_backend(2);
        wiz.invoke_next();
        let wins = WINDOWS.with(|l| l.borrow().clone());
        save(&dir, "wizard-container", wins.last().unwrap(), 920, 740);
        wiz.invoke_cancel();

        ui.invoke_more("avd:Pixel_7_API_34".into(), "features".into());
        let wins = WINDOWS.with(|l| l.borrow().clone());
        save(&dir, "features", wins.last().unwrap(), 680, 760);
        ui.invoke_more("avd:Pixel_7_API_34".into(), "bluetooth".into());
        handle_event(
            &ui,
            &st,
            Event::BtStatus {
                python: Some("C:/Python312/python.exe".into()),
                installed: false,
                emulator: Some("35.4.9".into()),
            },
        );
        let wins = WINDOWS.with(|l| l.borrow().clone());
        save(&dir, "bluetooth", wins.last().unwrap(), 720, 780);

        ui.invoke_open_setup();
        let manifest = Manifest { license_text: "Terms and Conditions\n\nThis is the Android Software Development Kit License Agreement\n\n1. Introduction ...".into(), cmdline_tools: installer::Archive { url: "u".into(), size: 148 << 20, sha1: "s".into() } };
        let jdk = JdkPackage {
            name: "x.zip".into(),
            url: "u".into(),
            sha256: "s".into(),
            size: 190 << 20,
        };
        handle_event(
            &ui,
            &st,
            Event::SetupInfo {
                manifest: Some(manifest),
                jdk: Some(jdk),
                vc: None,
            },
        );
        let wins = WINDOWS.with(|l| l.borrow().clone());
        save(&dir, "setup", wins.last().unwrap(), 760, 700);
        let setup_win = wins.last().unwrap().clone();
        for i in 1..=40 {
            handle_event(
                &ui,
                &st,
                Event::SetupLog(format!("ダウンロード中: package-{i}.zip  100%")),
            );
        }
        save(&dir, "setup-running", &setup_win, 760, 700);
        handle_event(&ui, &st, Event::SetupDone(Ok(())));
        // Let the button colour transition finish.
        std::thread::sleep(std::time::Duration::from_millis(400));
        save(&dir, "setup-done", &setup_win, 760, 700);

        ui.invoke_open_settings();
        handle_event(&ui, &st, Event::DiskUsage(vec![("/x/sdk".into(), 3 << 30)]));
        let wins = WINDOWS.with(|l| l.borrow().clone());
        save(&dir, "settings", wins.last().unwrap(), 560, 680);
    }
}

#[cfg(test)]
mod settings_tests {
    use super::{parse_limit, usage_text};

    #[test]
    fn limit_input_and_usage() {
        assert_eq!(parse_limit(" 20 "), Some(20));
        assert_eq!(parse_limit(""), Some(0));
        assert_eq!(parse_limit("0"), Some(0));
        assert_eq!(parse_limit("-1"), None);
        assert_eq!(parse_limit("1.5"), None);
        let gib = 1u64 << 30;
        assert_eq!(usage_text(gib / 2, Some(20 * gib)), "0.5 GB / 20.0 GB");
        assert_eq!(usage_text(gib, None), "1.0 GB（無制限）");
    }
}

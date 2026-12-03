//! Background work for the other backends (QEMU, containers), the guest
//! features (APK, feature panel, ARM check), the Bluetooth bridge and the
//! host checks. Results come back as `worker::Event`s.

use crate::worker::{DlState, Event};
use devman_core::armcompat::apk::{self, Limits};
use devman_core::btbridge::{self, BridgeManager, BumbleEnv};
use devman_core::container::{self, build, probe, ContainerOps, ContainerRepo, ContainerVm, Wsl};
use devman_core::hostcheck;
use devman_core::qemu::{HostCaps, QemuInstall, QemuRepo, QemuVm};
use devman_core::sdk::Tool;
use devman_core::settings::Settings;
use devman_core::{
    ArmSupport, Availability, Backend, CommandRunner, DeviceBridge, GuestOps, LaunchOptions,
    SdkBridge, SystemRunner, VmKey,
};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Everything a background job needs (a snapshot taken when it is sent).
#[derive(Clone)]
pub struct Ctx {
    pub bridge: Arc<SdkBridge>,
    pub runner: Arc<SystemRunner>,
    /// `<data dir>` (parent of the bundled SDK); `None` when unknown.
    pub data_dir: Option<PathBuf>,
    pub settings: Settings,
    pub bt: Arc<Mutex<BridgeManager>>,
}

#[derive(Debug, Clone)]
pub enum FeatureOp {
    Geo(f64, f64),
    Rotate(bool),
    Sms(String, String),
    Push(PathBuf),
}

/// A container to create, as entered in the wizard.
#[derive(Debug, Clone)]
pub struct NewContainer {
    pub name: String,
    pub port: u16,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub memory_mb: u32,
    pub translation: bool,
    pub binfmt: bool,
}

pub enum ExtCmd {
    /// QEMU VMs and containers with their running state.
    Others,
    HostChecks,
    LaunchAvd {
        name: String,
        opts: LaunchOptions,
        /// Check ARM support once booted (generation for stale results).
        verify: Option<u64>,
    },
    VerifyArm {
        key: VmKey,
        serial: String,
        gen: u64,
    },
    InstallApk {
        serial: String,
        path: PathBuf,
        force: bool,
    },
    Feature {
        serial: String,
        op: FeatureOp,
    },
    Webcams,
    QemuCreate {
        vm: QemuVm,
        disk_gb: u32,
    },
    QemuStart {
        name: String,
        from_iso: bool,
    },
    QemuStop {
        name: String,
        force: bool,
    },
    QemuDelete(String),
    QemuUpdate(QemuVm),
    QemuDuplicate(String, String),
    /// New resolution / DPI / memory: the container is created again, the data kept.
    CtrEdit {
        name: String,
        width: u32,
        height: u32,
        dpi: u32,
        memory_mb: u32,
    },
    CtrCreate {
        job: u64,
        spec: NewContainer,
        gen: u64,
    },
    CtrStart {
        name: String,
        gen: u64,
    },
    CtrStop(String),
    CtrScreen(String),
    CtrWipe(String),
    CtrDelete {
        name: String,
        with_data: bool,
    },
    CtrLogs(String),
    CtrSize(String),
    BtStatus,
    BtInstall,
    BtDongles,
}

fn err(msg: impl Into<String>) -> std::io::Error {
    std::io::Error::other(msg.into())
}

impl Ctx {
    fn data_dir(&self) -> std::io::Result<&Path> {
        self.data_dir
            .as_deref()
            .ok_or_else(|| err("データフォルダが分かりません"))
    }

    fn wsl_exe(&self) -> std::io::Result<PathBuf> {
        if !cfg!(all(windows, target_arch = "x86_64")) {
            return Err(err("コンテナ方式は x86_64 の Windows でのみ使えます"));
        }
        devman_core::syspath::wsl()
    }

    /// Distribution from the settings, or WSL's default.
    fn distro(&self, exe: &Path) -> std::io::Result<String> {
        let d = self.settings.container_distro.trim();
        if !d.is_empty() {
            return Ok(d.to_string());
        }
        let out = container::wsl_plain(&*self.runner, exe, &["-l", "-v"])?;
        probe::default_distro(&out.stdout)
            .ok_or_else(|| err("既定の WSL ディストリビューションが見つかりません"))
    }

    fn ops_for(&self, vm: &ContainerVm) -> std::io::Result<ContainerOps<'_>> {
        Ok(ContainerOps {
            wsl: Wsl {
                runner: &*self.runner,
                exe: self.wsl_exe()?,
                distro: vm.distro.clone(),
            },
        })
    }

    fn ctr(&self, name: &str) -> std::io::Result<ContainerVm> {
        ContainerRepo::new(self.data_dir()?).load(name)
    }

    fn sdk_root(&self) -> Option<PathBuf> {
        self.bridge.diag.sdk.as_ref().map(|s| s.path.clone())
    }

    fn scrcpy(&self) -> Option<PathBuf> {
        probe::find_scrcpy(&self.settings.scrcpy_path)
    }

    /// Installed API 36 x86_64 image with Google APIs (source of the ARM translation).
    fn arm_source_image(&self) -> Option<(PathBuf, String)> {
        let root = self.sdk_root()?;
        ["google_apis_playstore", "google_apis"]
            .iter()
            .map(|tag| format!("system-images/android-36/{tag}/x86_64/"))
            .find_map(|sysdir| {
                let dir = root.join(&sysdir);
                let rev = devman_core::profile::image_revision(&root, &sysdir)?;
                dir.join("system.img").is_file().then_some((dir, rev))
            })
    }
}

/// `adb connect` until the device answers (the container or VM is still booting).
fn connect_until(bridge: &SdkBridge, serial: &str, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if let Ok(m) = bridge.connect(serial) {
            let m = m.to_lowercase();
            if m.contains("connected to") && !m.contains("failed") && !m.contains("cannot") {
                return true;
            }
        }
        std::thread::sleep(Duration::from_secs(3));
    }
    false
}

/// Boot, then check ARM support on the running guest.
fn verify(ctx: &Ctx, key: &VmKey, serial: &str) -> std::io::Result<ArmSupport> {
    if !ctx.bridge.wait_boot(serial, Duration::from_secs(300))? {
        return Err(err("起動の完了を確認できませんでした"));
    }
    let support = ctx.bridge.arm_probe(serial)?.support();
    if key.backend == Backend::AndroidEmulator {
        ctx.bridge.record_arm(&key.name, &support)?;
    }
    Ok(support)
}

fn wait_avd_serial(ctx: &Ctx, name: &str, timeout: Duration) -> Option<String> {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if let Some(s) = ctx.bridge.list_virtual().ok().and_then(|v| {
            v.into_iter()
                .find(|d| d.avd.name == name)
                .and_then(|d| d.running_serial)
        }) {
            return Some(s);
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    None
}

fn open_screen(ctx: &Ctx, vm: &ContainerVm) -> std::io::Result<()> {
    let scrcpy = ctx
        .scrcpy()
        .ok_or_else(|| err("scrcpy が見つかりません（設定で実行ファイルを指定してください）"))?;
    ctx.runner.spawn_detached(
        &scrcpy,
        &[
            "-s".into(),
            vm.serial(),
            "--window-title".into(),
            format!("devman {}", vm.name),
        ],
        None,
    )
}

/// After the container runs: adb, screen, ARM check.
fn container_started(ctx: &Ctx, vm: &ContainerVm, gen: u64, send: &dyn Fn(Event)) {
    let serial = vm.serial();
    if !connect_until(&ctx.bridge, &serial, Duration::from_secs(120)) {
        send(Event::Error(format!(
            "{}: adb で接続できません（{serial}）。WSL の localhost 転送を確認してください",
            vm.name
        )));
        return;
    }
    send(Event::Status(format!(
        "{} に接続しました（{serial}）",
        vm.name
    )));
    if let Err(e) = open_screen(ctx, vm) {
        send(Event::Error(e.to_string()));
    }
    let key = VmKey::new(Backend::Container, &vm.name);
    match verify(ctx, &key, &serial) {
        Ok(support) => send(Event::ArmChecked { key, gen, support }),
        Err(e) => send(Event::Error(format!("{}: ARM 対応の確認: {e}", vm.name))),
    }
}

/// Lines and availability for the diagnostics view and the wizard cards.
fn host_checks(ctx: &Ctx) -> Event {
    let mut lines = Vec::new();
    let mut accel = false;
    match ctx.bridge.accel_check() {
        Ok(a) => lines.push({
            accel = a.usable;
            format!(
                "{} ハードウェア仮想化: {}{}",
                if a.usable { "✔" } else { "✘" },
                a.kind.clone().unwrap_or_else(|| "-".into()),
                if a.usable {
                    String::new()
                } else {
                    format!("（{}）{}", a.message, hostcheck::accel_help())
                }
            )
        }),
        Err(e) => lines.push(format!("ハードウェア仮想化: 確認できません（{e}）")),
    }
    lines.push(format!(
        "エミュレーター: {}",
        ctx.bridge
            .emulator_version()
            .unwrap_or_else(|| "未検出".into())
    ));
    let python = btbridge::find_python(&*ctx.runner);
    let bumble = ctx
        .data_dir
        .as_deref()
        .map(|d| BumbleEnv::new(d).installed())
        .unwrap_or(false);
    lines.push(format!(
        "Python: {} / Bumble {}: {}",
        python
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "未検出".into()),
        btbridge::BUMBLE_VERSION,
        if bumble { "導入済み" } else { "未導入" }
    ));
    let q = QemuInstall::find(&ctx.settings.qemu_path);
    let qemu = QemuInstall::availability(q.as_ref());
    lines.push(format!(
        "QEMU: {}",
        q.as_ref()
            .map(|q| q.dir.display().to_string())
            .unwrap_or_else(|| "未検出".into())
    ));
    let container = match (ctx.wsl_exe(), ctx.data_dir()) {
        (Ok(exe), Ok(data)) => {
            let distro = ctx.distro(&exe).unwrap_or_default();
            let input = probe::ProbeInput {
                distro,
                translation: false,
                adb: ctx.bridge.diag.tool(Tool::Adb).is_some(),
                scrcpy: ctx.scrcpy(),
                arm_image: ctx.arm_source_image().is_some(),
            };
            let r = probe::probe_cached(&*ctx.runner, &exe, data, &input);
            lines.push(format!("コンテナ（WSL: {}）:", r.distro));
            lines.extend(r.lines().into_iter().map(|l| format!("  {l}")));
            r.availability()
        }
        (Err(e), _) | (_, Err(e)) => {
            lines.push(format!("コンテナ: {e}"));
            Availability::Unsupported(e.to_string())
        }
    };
    Event::HostInfo {
        lines,
        accel,
        qemu,
        container,
    }
}

fn others(ctx: &Ctx) -> Event {
    let Some(data) = ctx.data_dir.as_deref() else {
        return Event::Others {
            qemu: vec![],
            containers: vec![],
            error: None,
        };
    };
    let repo = QemuRepo::new(data);
    let qemu = repo
        .list()
        .into_iter()
        .map(|vm| {
            let running = repo.is_running(&vm);
            (vm, running)
        })
        .collect();
    let defs = ContainerRepo::new(data).list();
    let mut error = None;
    let mut containers = Vec::new();
    let mut by_distro: std::collections::BTreeMap<String, Vec<ContainerVm>> = Default::default();
    for c in defs {
        by_distro.entry(c.distro.clone()).or_default().push(c);
    }
    for (distro, list) in by_distro {
        let states = ctx.wsl_exe().and_then(|exe| {
            ContainerOps {
                wsl: Wsl {
                    runner: &*ctx.runner,
                    exe,
                    distro: distro.clone(),
                },
            }
            .states()
        });
        if let Err(e) = &states {
            error = Some(format!("コンテナの状態を取得できません（{distro}）: {e}"));
        }
        for c in list {
            let st = states
                .as_ref()
                .ok()
                .map(|m| m.get(&c.id).copied().unwrap_or(false));
            containers.push((c, st));
        }
    }
    Event::Others {
        qemu,
        containers,
        error,
    }
}

fn launch_avd(ctx: &Ctx, name: &str, mut opts: LaunchOptions, send: &dyn Fn(Event)) -> bool {
    let profile = ctx.bridge.load_profile(name).unwrap_or_default();
    opts.host_audio = profile.feature_bool("host_audio");
    let mut bt_started = false;
    if let (true, Some(idx), Ok(data)) = (
        profile.bluetooth.enabled,
        profile.bluetooth.usb_index,
        ctx.data_dir(),
    ) {
        let version = ctx.bridge.emulator_version().unwrap_or_default();
        if !btbridge::version_at_least(&version, &btbridge::MIN_EMULATOR) {
            send(Event::Error(format!(
                "Bluetooth ブリッジにはエミュレーター 33.1.4.0 以上が必要です（現在: {version}）。Bluetooth なしで起動します"
            )));
        } else {
            let env = BumbleEnv::new(data);
            let log = ctx.bridge.log_dir.join(format!("bt-{name}.log"));
            let _ = std::fs::create_dir_all(&ctx.bridge.log_dir);
            let r = ctx.bt.lock().unwrap_or_else(|e| e.into_inner()).start(
                &*ctx.runner,
                &env,
                &log,
                name,
                idx,
                Duration::from_secs(20),
            );
            match r {
                Ok(port) => {
                    opts.bt_endpoint = Some(port);
                    bt_started = true;
                }
                Err(e) => send(Event::Error(format!(
                    "Bluetooth ブリッジを開始できません: {e}（Bluetooth なしで起動します）"
                ))),
            }
        }
    }
    let r = ctx.bridge.launch(name, &opts);
    let started = r.is_ok();
    match r {
        Ok(()) => send(Event::Status(format!("{name} を起動しました"))),
        Err(e) => send(Event::Error(e.to_string())),
    }
    let stop_bt = || {
        if bt_started {
            ctx.bt.lock().unwrap_or_else(|e| e.into_inner()).stop(name);
        }
    };
    if !started {
        stop_bt();
        return false;
    }
    // The emulator fails fast (no acceleration, GPU) and only says so in its log.
    let log = ctx.bridge.log_path(name);
    for _ in 0..24 {
        std::thread::sleep(Duration::from_millis(500));
        let text = std::fs::read(&log)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if let Some(msg) = devman_core::bridge::diagnose_emulator_log(&text) {
            send(Event::Error(format!("{name}: {msg}")));
            stop_bt();
            return false;
        }
        if hostcheck::gpu_failure(&text) {
            send(Event::Error(format!(
                "{name}: GPU の初期化に失敗した可能性があります。Edit でグラフィックスを swiftshader_indirect に変更して再起動してください"
            )));
            break;
        }
    }
    true
}

pub fn spawn(ctx: Ctx, cmd: ExtCmd, tx: Sender<Event>) {
    std::thread::spawn(move || {
        let send = |e: Event| {
            let _ = tx.send(e);
        };
        let ok = |r: std::io::Result<()>, msg: String| match r {
            Ok(()) => send(Event::Status(msg)),
            Err(e) => send(Event::Error(e.to_string())),
        };
        match cmd {
            ExtCmd::Others => send(others(&ctx)),
            ExtCmd::HostChecks => send(host_checks(&ctx)),
            ExtCmd::LaunchAvd {
                name,
                opts,
                verify: v,
            } => {
                if launch_avd(&ctx, &name, opts, &send) {
                    if let Some(gen) = v {
                        let key = VmKey::new(Backend::AndroidEmulator, &name);
                        match wait_avd_serial(&ctx, &name, Duration::from_secs(180)) {
                            Some(serial) => match verify(&ctx, &key, &serial) {
                                Ok(support) => send(Event::ArmChecked { key, gen, support }),
                                Err(e) => {
                                    send(Event::Error(format!("{name}: ARM 対応の確認: {e}")))
                                }
                            },
                            None => send(Event::Error(format!(
                                "{name}: 起動を確認できないため ARM 対応の確認を中止しました"
                            ))),
                        }
                    }
                }
            }
            ExtCmd::VerifyArm { key, serial, gen } => match verify(&ctx, &key, &serial) {
                Ok(support) => send(Event::ArmChecked { key, gen, support }),
                Err(e) => send(Event::Error(format!("{}: ARM 対応の確認: {e}", key.name))),
            },
            ExtCmd::InstallApk {
                serial,
                path,
                force,
            } => {
                let r = (|| -> std::io::Result<Option<String>> {
                    let spec = ctx.bridge.device_spec(&serial)?;
                    let set = apk::prepare(&path, &spec, &Limits::default())?;
                    if !set.abi_compatible && !force {
                        send(Event::ApkMismatch {
                            serial: serial.clone(),
                            path: path.clone(),
                            abis: set.abis.clone(),
                            device: spec.abis.clone(),
                        });
                        return Ok(None);
                    }
                    ctx.bridge.install_apks(&serial, &set.files).map(Some)
                })();
                match r {
                    Ok(Some(m)) => send(Event::Status(format!(
                        "{} をインストールしました（{m}）",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ))),
                    Ok(None) => {}
                    Err(e) => send(Event::Error(e.to_string())),
                }
            }
            ExtCmd::Feature { serial, op } => {
                let r = match &op {
                    FeatureOp::Geo(lat, lon) => ctx
                        .bridge
                        .geo_fix(&serial, *lat, *lon)
                        .map(|_| "位置情報を送りました".to_string()),
                    FeatureOp::Rotate(l) => ctx
                        .bridge
                        .set_orientation(&serial, *l)
                        .map(|_| "向きを変えました".to_string()),
                    FeatureOp::Sms(from, text) => ctx
                        .bridge
                        .send_sms(&serial, from, text)
                        .map(|_| "SMS を送りました".to_string()),
                    FeatureOp::Push(p) => ctx.bridge.push_download(&serial, p),
                };
                send(Event::FeatureResult(r.map_err(|e| e.to_string())));
            }
            ExtCmd::Webcams => match ctx.bridge.webcams() {
                Ok(v) => send(Event::Webcams(v)),
                Err(e) => send(Event::FeatureResult(Err(e.to_string()))),
            },
            ExtCmd::QemuCreate { vm, disk_gb } => {
                let name = vm.name.clone();
                let r = (|| {
                    let install = QemuInstall::find(&ctx.settings.qemu_path)
                        .ok_or_else(|| err("QEMU が見つかりません"))?;
                    QemuRepo::new(ctx.data_dir()?)
                        .create(&*ctx.runner, &install, vm, disk_gb)
                        .map(|_| ())
                })();
                ok(r, format!("{name} を作成しました"));
            }
            ExtCmd::QemuStart { name, from_iso } => {
                let r = (|| -> std::io::Result<Option<u16>> {
                    let install = QemuInstall::find(&ctx.settings.qemu_path)
                        .ok_or_else(|| err("QEMU が見つかりません"))?;
                    let accel = ctx.bridge.accel_check().map(|a| a.usable).unwrap_or(false);
                    let repo = QemuRepo::new(ctx.data_dir()?);
                    repo.start(
                        &*ctx.runner,
                        &install,
                        &HostCaps::detect(accel),
                        &name,
                        from_iso,
                    )?;
                    Ok(repo.load(&name)?.adb_port)
                })();
                match r {
                    Ok(port) => {
                        send(Event::Status(format!("{name} を起動しました")));
                        if let Some(p) = port {
                            let serial = format!("127.0.0.1:{p}");
                            if connect_until(&ctx.bridge, &serial, Duration::from_secs(90)) {
                                send(Event::Status(format!(
                                    "{name} に adb で接続しました（{serial}）"
                                )));
                            }
                        }
                    }
                    Err(e) => send(Event::Error(e.to_string())),
                }
            }
            ExtCmd::QemuStop { name, force } => {
                let r = ctx
                    .data_dir()
                    .and_then(|d| QemuRepo::new(d).stop(&name, force));
                ok(
                    r,
                    if force {
                        format!("{name} を強制終了しました")
                    } else {
                        format!("{name} にシャットダウンを要求しました")
                    },
                );
            }
            ExtCmd::QemuDelete(name) => {
                let r = ctx.data_dir().and_then(|d| QemuRepo::new(d).delete(&name));
                ok(r, format!("{name} を削除しました"));
            }
            ExtCmd::QemuUpdate(vm) => {
                let name = vm.name.clone();
                let r = ctx.data_dir().and_then(|d| QemuRepo::new(d).update(&vm));
                ok(r, format!("{name} の設定を保存しました"));
            }
            ExtCmd::QemuDuplicate(src, dst) => {
                let r = ctx
                    .data_dir()
                    .and_then(|d| QemuRepo::new(d).duplicate(&src, &dst))
                    .map(|_| ());
                ok(r, format!("{dst} を作成しました"));
            }
            ExtCmd::CtrEdit {
                name,
                width,
                height,
                dpi,
                memory_mb,
            } => {
                let r = ctx.ctr(&name).and_then(|vm| {
                    let new = ContainerVm {
                        width,
                        height,
                        dpi,
                        memory_mb,
                        ..vm
                    };
                    new.validate()?;
                    let _ = ctx.bridge.disconnect(&new.serial());
                    ctx.ops_for(&new)?.recreate(&new)?;
                    ContainerRepo::new(ctx.data_dir()?).save(&new)
                });
                ok(
                    r,
                    format!("{name} を新しい設定で作り直しました（データは残っています）"),
                );
            }
            ExtCmd::CtrCreate { job, spec, gen } => {
                let dl = |state: DlState| {
                    send(Event::Download {
                        job,
                        name: spec.name.clone(),
                        state,
                    })
                };
                let run = |text: &str| {
                    dl(DlState::Running {
                        text: text.to_string(),
                        pct: None,
                    })
                };
                let r = (|| -> std::io::Result<ContainerVm> {
                    let data = ctx.data_dir()?.to_path_buf();
                    let exe = ctx.wsl_exe()?;
                    let distro = ctx.distro(&exe)?;
                    run("ホストの条件を確認しています…");
                    // Fresh check right before creating (not the cached one).
                    let input = probe::ProbeInput {
                        distro: distro.clone(),
                        translation: spec.translation,
                        adb: ctx.bridge.diag.tool(Tool::Adb).is_some(),
                        scrcpy: ctx.scrcpy(),
                        arm_image: ctx.arm_source_image().is_some(),
                    };
                    let pr = probe::probe(&*ctx.runner, &exe, &input);
                    let _ = probe::ProbeCache::new(&data).put(&pr);
                    match pr.availability() {
                        Availability::Ready => {}
                        Availability::NeedsSetup(v) => {
                            return Err(err(format!("条件を満たしていません: {}", v.join(" / "))))
                        }
                        Availability::Unsupported(s) => return Err(err(s)),
                    }
                    let engine = pr
                        .engine
                        .clone()
                        .ok_or_else(|| err("Docker Engine を確認できません"))?;
                    let wsl = Wsl {
                        runner: &*ctx.runner,
                        exe: exe.clone(),
                        distro: distro.clone(),
                    };
                    let mut vm = ContainerVm {
                        name: spec.name.clone(),
                        id: container::new_id(),
                        distro,
                        engine,
                        image: format!("{}@{}", container::BASE_IMAGE, container::BASE_DIGEST),
                        port: spec.port,
                        width: spec.width,
                        height: spec.height,
                        dpi: spec.dpi,
                        memory_mb: spec.memory_mb,
                        translation: spec.translation,
                        binfmt: spec.binfmt && spec.translation,
                        props: vec![],
                    };
                    vm.validate()?;
                    if spec.translation {
                        let (dir, rev) = ctx.arm_source_image().ok_or_else(|| {
                            err("API 36 の x86_64 Google APIs / Play イメージがありません")
                        })?;
                        let built = build::build(
                            &wsl,
                            &build::BuildRequest {
                                image_dir: &dir,
                                api: "36",
                                revision: &rev,
                                binfmt: vm.binfmt,
                                data_dir: &data,
                            },
                            &mut |l| run(l),
                        )?;
                        vm.image = built.tag;
                        vm.props = built.props;
                    }
                    let repo = ContainerRepo::new(&data);
                    repo.add(&vm)?;
                    run("コンテナを作成しています…");
                    let ops = ContainerOps { wsl };
                    let _busy = container::BusyGuard::take(&vm.id)?;
                    ops.ensure(&vm)?;
                    Ok(vm)
                })();
                match r {
                    Ok(vm) => {
                        dl(DlState::Done);
                        send(Event::Status(format!("{} を作成しました", vm.name)));
                        container_started(&ctx, &vm, gen, &send);
                    }
                    Err(e) => {
                        dl(DlState::Failed(e.to_string()));
                        send(Event::Error(e.to_string()));
                    }
                }
            }
            ExtCmd::CtrStart { name, gen } => {
                let r = ctx.ctr(&name).and_then(|vm| {
                    ctx.ops_for(&vm)?.start(&vm)?;
                    Ok(vm)
                });
                match r {
                    Ok(vm) => {
                        send(Event::Status(format!("{name} を起動しました")));
                        container_started(&ctx, &vm, gen, &send);
                    }
                    Err(e) => send(Event::Error(e.to_string())),
                }
            }
            ExtCmd::CtrStop(name) => {
                let r = ctx.ctr(&name).and_then(|vm| {
                    let _ = ctx.bridge.disconnect(&vm.serial());
                    ctx.ops_for(&vm)?.stop(&vm)
                });
                ok(r, format!("{name} を停止しました"));
            }
            ExtCmd::CtrScreen(name) => {
                let r = ctx.ctr(&name).and_then(|vm| open_screen(&ctx, &vm));
                ok(r, format!("{name} の画面を開きました"));
            }
            ExtCmd::CtrWipe(name) => {
                let r = ctx.ctr(&name).and_then(|vm| {
                    let _ = ctx.bridge.disconnect(&vm.serial());
                    ctx.ops_for(&vm)?.wipe(&vm)
                });
                ok(r, format!("{name} のデータを初期化しました"));
            }
            ExtCmd::CtrDelete { name, with_data } => {
                let r = ctx.ctr(&name).and_then(|vm| {
                    let _ = ctx.bridge.disconnect(&vm.serial());
                    ctx.ops_for(&vm)?.delete(&vm, with_data)?;
                    ContainerRepo::new(ctx.data_dir()?).remove(&name)
                });
                ok(
                    r,
                    if with_data {
                        format!("{name} をデータごと削除しました")
                    } else {
                        format!("{name} を削除しました（データのボリュームは残しています）")
                    },
                );
            }
            ExtCmd::CtrLogs(name) => {
                let r = ctx.ctr(&name).and_then(|vm| ctx.ops_for(&vm)?.logs(&vm));
                send(Event::Text {
                    title: format!("Logs: {name}"),
                    text: r.unwrap_or_else(|e| e.to_string()),
                });
            }
            ExtCmd::CtrSize(name) => {
                let r = ctx
                    .ctr(&name)
                    .and_then(|vm| ctx.ops_for(&vm)?.volume_size(&vm));
                send(Event::CtrSize(
                    name,
                    match r {
                        Ok(Some(s)) => s,
                        Ok(None) => "—".into(),
                        Err(e) => format!("取得できません: {e}"),
                    },
                ));
            }
            ExtCmd::BtStatus => {
                let python = btbridge::find_python(&*ctx.runner);
                let installed = ctx
                    .data_dir
                    .as_deref()
                    .map(|d| BumbleEnv::new(d).installed())
                    .unwrap_or(false);
                send(Event::BtStatus {
                    python,
                    installed,
                    emulator: ctx.bridge.emulator_version(),
                });
            }
            ExtCmd::BtInstall => {
                let r = (|| {
                    let python = btbridge::find_python(&*ctx.runner).ok_or_else(|| {
                        err("Python 3.11 以上が見つかりません（python.org から導入してください）")
                    })?;
                    BumbleEnv::new(ctx.data_dir()?).install(&*ctx.runner, &python, &mut |l| {
                        send(Event::BtLog(l.to_string()))
                    })
                })();
                match r {
                    Ok(()) => send(Event::BtLog("Bumble を導入しました".into())),
                    Err(e) => send(Event::BtLog(format!("エラー: {e}"))),
                }
                let installed = ctx
                    .data_dir
                    .as_deref()
                    .map(|d| BumbleEnv::new(d).installed())
                    .unwrap_or(false);
                send(Event::BtStatus {
                    python: btbridge::find_python(&*ctx.runner),
                    installed,
                    emulator: ctx.bridge.emulator_version(),
                });
            }
            ExtCmd::BtDongles => {
                let r = ctx
                    .data_dir()
                    .and_then(|d| BumbleEnv::new(d).dongles(&*ctx.runner));
                send(Event::BtDongles(r.map_err(|e| e.to_string())));
            }
        }
    });
}

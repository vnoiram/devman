//! Android in a container: Redroid on Docker Engine inside WSL2.
//!
//! devman only touches containers and volumes named `devman-…` that carry
//! both the `devman.managed=1` label and the management id recorded in the
//! device's definition. Ports are published on 127.0.0.1 only. Images built
//! here (with ARM translation taken from the user's own SDK image) are never
//! pushed anywhere.

pub mod build;
pub mod probe;

use crate::runner::{CommandRunner, Output};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Redroid base image, pinned by digest.
pub const BASE_IMAGE: &str = "redroid/redroid:16.0.0-latest";
pub const BASE_DIGEST: &str =
    "sha256:d89f520484bd16aac244e9832a150f72a8b9296f0b4439f3667c8181d1f3b77f";
pub const LABEL_MANAGED: &str = "devman.managed";
pub const LABEL_ID: &str = "devman.id";

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// `[A-Za-z0-9_-]{1,40}`: becomes part of container and volume names.
pub fn valid_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Output of `wsl.exe` is UTF-16 on older WSL versions (without `WSL_UTF8`);
/// read as UTF-8 it shows up with NUL bytes between the characters.
pub fn decode_wsl(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '\0' && c != '\u{feff}')
        .collect()
}

/// Commands inside one WSL distribution. Arguments are passed as an array
/// (`wsl.exe -d <distro> -e <program> <args…>`), never through a shell.
pub struct Wsl<'a> {
    pub runner: &'a dyn CommandRunner,
    pub exe: PathBuf,
    pub distro: String,
}

impl Wsl<'_> {
    pub fn exec(&self, args: &[&str]) -> io::Result<Output> {
        let mut a: Vec<String> = vec!["-d".into(), self.distro.clone(), "-e".into()];
        a.extend(args.iter().map(|s| s.to_string()));
        let mut out = self.runner.run_env(&self.exe, &a, &[("WSL_UTF8", "1")])?;
        out.stdout = decode_wsl(&out.stdout);
        out.stderr = decode_wsl(&out.stderr);
        Ok(out)
    }

    pub fn docker(&self, args: &[&str]) -> io::Result<Output> {
        let mut a = vec!["docker"];
        a.extend_from_slice(args);
        self.exec(&a)
    }

    /// Windows path → path inside the distribution.
    pub fn path(&self, win: &Path) -> io::Result<String> {
        let w = win.display().to_string();
        let out = self.exec(&["wslpath", "-a", &w])?;
        let p = out.stdout.trim();
        if !out.success() || !p.starts_with('/') || p.contains('\n') {
            return Err(err(format!("WSL のパスに変換できません: {w}")));
        }
        Ok(p.to_string())
    }
}

/// `wsl.exe` itself (no distribution), e.g. `--status`, `-l -v`.
pub fn wsl_plain(runner: &dyn CommandRunner, exe: &Path, args: &[&str]) -> io::Result<Output> {
    let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let mut out = runner.run_env(exe, &a, &[("WSL_UTF8", "1")])?;
    out.stdout = decode_wsl(&out.stdout);
    out.stderr = decode_wsl(&out.stderr);
    Ok(out)
}

fn check(out: Output, what: &str) -> io::Result<Output> {
    if out.success() {
        Ok(out)
    } else {
        let msg = format!("{}\n{}", out.stdout, out.stderr);
        let last = msg
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .unwrap_or("")
            .to_string();
        Err(err(format!("{what} 失敗: {last}")))
    }
}

/// A container device as devman records it (`<data dir>/containers/<name>.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerVm {
    pub name: String,
    /// Management id, also set as the `devman.id` label on the container and volume.
    pub id: String,
    pub distro: String,
    /// Docker Engine id (`docker info .ID`) the device was created on.
    pub engine: String,
    /// Image to run (pinned base, or a locally built `devman/redroid-arm:…`).
    pub image: String,
    pub port: u16,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    /// Memory limit in MB (0 = none).
    pub memory_mb: u32,
    pub translation: bool,
    /// ARM executables via binfmt_misc (affects the whole WSL2 VM; off by default).
    pub binfmt: bool,
    /// Android properties passed at start (translation settings).
    pub props: Vec<(String, String)>,
}

const VERSION: u64 = 1;

/// A property devman passes to Redroid: `ro.` keys and plain values only.
pub fn valid_prop(k: &str, v: &str) -> bool {
    k.starts_with("ro.")
        && k.len() <= 92
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_'))
        && v.len() <= 92
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ',' | '-'))
}

/// Random management id (hex), from std's per-process random hasher keys.
pub fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    h.write_u128(t);
    h.write_u32(std::process::id());
    format!("{:016x}", h.finish())
}

impl ContainerVm {
    pub fn container(&self) -> String {
        format!("devman-{}", self.name)
    }

    pub fn volume(&self) -> String {
        format!("devman-{}-data", self.name)
    }

    /// adb serial (`127.0.0.1:<port>`).
    pub fn serial(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    pub fn to_json(&self) -> String {
        let props: serde_json::Map<String, Value> = self
            .props
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        serde_json::to_string_pretty(&json!({
            "version": VERSION,
            "name": self.name,
            "id": self.id,
            "distro": self.distro,
            "engine": self.engine,
            "image": self.image,
            "port": self.port,
            "width": self.width,
            "height": self.height,
            "dpi": self.dpi,
            "memory_mb": self.memory_mb,
            "translation": self.translation,
            "binfmt": self.binfmt,
            "props": props,
        }))
        .unwrap_or_default()
    }

    pub fn from_json(text: &str) -> io::Result<Self> {
        let v: Value = serde_json::from_str(text).map_err(|e| err(format!("container: {e}")))?;
        if v.get("version").and_then(Value::as_u64) != Some(VERSION) {
            return Err(err("container: 対応していない版です"));
        }
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let n = |k: &str| {
            v.get(k)
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0)
        };
        let props: Vec<(String, String)> = v
            .get("props")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .filter(|(k, v)| valid_prop(k, v))
                    .collect()
            })
            .unwrap_or_default();
        let vm = Self {
            name: s("name"),
            id: s("id"),
            distro: s("distro"),
            engine: s("engine"),
            image: s("image"),
            port: u16::try_from(n("port")).unwrap_or(0),
            width: n("width"),
            height: n("height"),
            dpi: n("dpi"),
            memory_mb: n("memory_mb"),
            translation: v
                .get("translation")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            binfmt: v.get("binfmt").and_then(Value::as_bool).unwrap_or(false),
            props,
        };
        vm.validate()?;
        Ok(vm)
    }

    pub fn validate(&self) -> io::Result<()> {
        let image_ok = !self.image.is_empty()
            && self.image.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '/' | ':' | '.' | '_' | '-' | '@')
            })
            && !self.image.starts_with('-');
        if !valid_name(&self.name) {
            return Err(err("名前は英数字・_ - で 40 文字以内にしてください"));
        }
        if self.id.is_empty() || !self.id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(err("管理 ID が不正です"));
        }
        if !image_ok {
            return Err(err("イメージ名が不正です"));
        }
        if self.port < 1024 {
            return Err(err("ポートは 1024 以上にしてください"));
        }
        if !(320..=4096).contains(&self.width)
            || !(320..=4096).contains(&self.height)
            || !(120..=640).contains(&self.dpi)
        {
            return Err(err(
                "解像度は 320〜4096、DPI は 120〜640 で指定してください",
            ));
        }
        if self.distro.is_empty()
            || self.distro.starts_with('-')
            || self.distro.contains(char::is_whitespace)
        {
            return Err(err("WSL のディストリビューション名が不正です"));
        }
        Ok(())
    }

    /// Properties passed at start: the translation's, or for a device
    /// without translation, an ABI list without ARM so ARM-only apps are
    /// refused at install instead of crashing (the base image declares
    /// arm64-v8a without shipping a translator).
    pub fn start_props(&self) -> Vec<(String, String)> {
        let mut p: Vec<(String, String)> = self.props.clone();
        let mut set = |k: &str, v: &str| {
            if !p.iter().any(|(pk, _)| pk == k) {
                p.push((k.to_string(), v.to_string()));
            }
        };
        if self.translation {
            set("ro.product.cpu.abilist", "x86_64,arm64-v8a,x86");
            set("ro.product.cpu.abilist64", "x86_64,arm64-v8a");
            set(
                "ro.enable.native.bridge.exec",
                if self.binfmt { "1" } else { "0" },
            );
        } else {
            set("ro.product.cpu.abilist", "x86_64,x86");
            set("ro.product.cpu.abilist64", "x86_64");
            set("ro.product.cpu.abilist32", "x86");
        }
        p.retain(|(k, v)| valid_prop(k, v));
        // binfmt_misc registration stays off unless explicitly chosen.
        if !self.binfmt {
            for (k, v) in p.iter_mut() {
                if k == "ro.enable.native.bridge.exec" {
                    *v = "0".into();
                }
            }
        }
        p
    }
}

/// `docker volume create` with both labels.
pub fn volume_create_args(vm: &ContainerVm) -> Vec<String> {
    vec![
        "volume".into(),
        "create".into(),
        "--label".into(),
        format!("{LABEL_MANAGED}=1"),
        "--label".into(),
        format!("{LABEL_ID}={}", vm.id),
        vm.volume(),
    ]
}

/// `docker run` for the device: privileged (Redroid needs it), both labels,
/// the data volume, adb on 127.0.0.1 only, software GPU.
pub fn run_args(vm: &ContainerVm) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--privileged".into(),
        "--name".into(),
        vm.container(),
        "--label".into(),
        format!("{LABEL_MANAGED}=1"),
        "--label".into(),
        format!("{LABEL_ID}={}", vm.id),
        "-v".into(),
        format!("{}:/data", vm.volume()),
        "-p".into(),
        format!("127.0.0.1:{}:5555", vm.port),
    ];
    if vm.memory_mb > 0 {
        a.push("--memory".into());
        a.push(format!("{}m", vm.memory_mb));
    }
    a.push(vm.image.clone());
    a.push(format!("androidboot.redroid_width={}", vm.width));
    a.push(format!("androidboot.redroid_height={}", vm.height));
    a.push(format!("androidboot.redroid_dpi={}", vm.dpi));
    a.push("androidboot.redroid_gpu_mode=guest".into());
    a.extend(
        vm.start_props()
            .into_iter()
            .map(|(k, v)| format!("{k}={v}")),
    );
    a
}

/// Whether a `{{json .Labels}}` value carries both devman labels for `id`.
pub fn labels_match(json_labels: &str, id: &str) -> bool {
    let v: Value = serde_json::from_str(json_labels.trim()).unwrap_or(Value::Null);
    v.get(LABEL_MANAGED).and_then(Value::as_str) == Some("1")
        && v.get(LABEL_ID).and_then(Value::as_str) == Some(id)
}

/// Container definitions under `<data dir>/containers`.
#[derive(Debug, Clone)]
pub struct ContainerRepo {
    pub root: PathBuf,
}

impl ContainerRepo {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("containers"),
        }
    }

    fn path(&self, name: &str) -> io::Result<PathBuf> {
        if !valid_name(name) {
            return Err(err("名前が不正です"));
        }
        Ok(self.root.join(format!("{name}.json")))
    }

    pub fn list(&self) -> Vec<ContainerVm> {
        let mut v: Vec<ContainerVm> = std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let vm = ContainerVm::from_json(&std::fs::read_to_string(e.path()).ok()?).ok()?;
                (e.file_name().to_str()? == format!("{}.json", vm.name)).then_some(vm)
            })
            .collect();
        v.sort_by_key(|c| c.name.to_lowercase());
        v
    }

    pub fn load(&self, name: &str) -> io::Result<ContainerVm> {
        let vm = ContainerVm::from_json(&std::fs::read_to_string(self.path(name)?)?)?;
        if vm.name != name {
            return Err(err("定義の名前がファイル名と一致しません"));
        }
        Ok(vm)
    }

    pub fn save(&self, vm: &ContainerVm) -> io::Result<()> {
        vm.validate()?;
        std::fs::create_dir_all(&self.root)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.root)?;
        io::Write::write_all(&mut tmp, vm.to_json().as_bytes())?;
        tmp.persist(self.path(&vm.name)?).map_err(|e| e.error)?;
        Ok(())
    }

    /// Create a definition; fails if one with the name exists.
    pub fn add(&self, vm: &ContainerVm) -> io::Result<()> {
        if self.path(&vm.name)?.exists() {
            return Err(err(format!("{} はすでにあります", vm.name)));
        }
        self.save(vm)
    }

    pub fn remove(&self, name: &str) -> io::Result<()> {
        std::fs::remove_file(self.path(name)?)
    }

    /// A free port for a new device, from 5600 up, not used by any definition.
    pub fn next_port(&self) -> u16 {
        let used: HashSet<u16> = self.list().iter().map(|c| c.port).collect();
        (5600..6600)
            .find(|p| !used.contains(p) && std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok())
            .unwrap_or(5600)
    }
}

/// State of the device's container and volume in the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspect {
    pub running: bool,
    pub labels_ok: bool,
    pub mounts: Vec<String>,
}

/// Management ids with an operation in progress (create, wipe, delete…).
static BUSY: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// One operation at a time per device.
pub struct BusyGuard(String);

impl BusyGuard {
    pub fn take(id: &str) -> io::Result<Self> {
        let mut b = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        if b.iter().any(|x| x == id) {
            return Err(err("このコンテナは別の操作の途中です"));
        }
        b.push(id.to_string());
        Ok(Self(id.to_string()))
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|x| x != &self.0);
    }
}

/// Docker operations for container devices.
pub struct ContainerOps<'a> {
    pub wsl: Wsl<'a>,
}

impl ContainerOps<'_> {
    fn not_found(out: &Output) -> bool {
        let t = format!("{}{}", out.stdout, out.stderr).to_lowercase();
        t.contains("no such")
    }

    /// The engine the device was made on must still be the one in use.
    pub fn check_engine(&self, vm: &ContainerVm) -> io::Result<()> {
        let out = check(
            self.wsl.docker(&["info", "--format", "{{.ID}}"])?,
            "docker info",
        )?;
        if out.stdout.trim() != vm.engine {
            return Err(err(
                "Docker Engine が作成時と異なります（接続先が変わった可能性があります）。操作を中止しました",
            ));
        }
        Ok(())
    }

    pub fn inspect_container(&self, vm: &ContainerVm) -> io::Result<Option<Inspect>> {
        let out = self.wsl.docker(&[
            "container",
            "inspect",
            "--format",
            "{{json .Config.Labels}}|{{.State.Running}}|{{range .Mounts}}{{.Name}};{{end}}",
            &vm.container(),
        ])?;
        if !out.success() {
            if Self::not_found(&out) {
                return Ok(None);
            }
            return check(out, "docker inspect").map(|_| None);
        }
        let line = out.stdout.trim();
        let mut parts = line.splitn(3, '|');
        let labels = parts.next().unwrap_or("");
        let running = parts.next() == Some("true");
        let mounts = parts
            .next()
            .unwrap_or("")
            .split(';')
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .collect();
        Ok(Some(Inspect {
            running,
            labels_ok: labels_match(labels, &vm.id),
            mounts,
        }))
    }

    /// `Some(labels_ok)` when the volume exists.
    pub fn inspect_volume(&self, vm: &ContainerVm) -> io::Result<Option<bool>> {
        let out = self.wsl.docker(&[
            "volume",
            "inspect",
            "--format",
            "{{json .Labels}}",
            &vm.volume(),
        ])?;
        if !out.success() {
            if Self::not_found(&out) {
                return Ok(None);
            }
            return check(out, "docker volume inspect").map(|_| None);
        }
        Ok(Some(labels_match(&out.stdout, &vm.id)))
    }

    fn owned_container(&self, vm: &ContainerVm) -> io::Result<Option<Inspect>> {
        match self.inspect_container(vm)? {
            Some(i) if !i.labels_ok => Err(err(format!(
                "{} は devman の管理下にないコンテナです。触れずに中止しました",
                vm.container()
            ))),
            other => Ok(other),
        }
    }

    /// Create whatever is missing: the labelled volume, then the container.
    /// An existing volume or container with other labels is never used.
    pub fn ensure(&self, vm: &ContainerVm) -> io::Result<()> {
        vm.validate()?;
        self.check_engine(vm)?;
        match self.inspect_volume(vm)? {
            Some(true) => {}
            Some(false) => {
                return Err(err(format!(
                    "同じ名前のボリューム {} が既にあり、devman の管理下にありません。既存のデータを残して中止しました",
                    vm.volume()
                )))
            }
            None => {
                let a = volume_create_args(vm);
                let a: Vec<&str> = a.iter().map(String::as_str).collect();
                check(self.wsl.docker(&a)?, "docker volume create")?;
                // `volume create` returns an existing volume as is: check again.
                if self.inspect_volume(vm)? != Some(true) {
                    return Err(err("ボリュームのラベルを確認できません。中止しました"));
                }
            }
        }
        match self.owned_container(vm)? {
            Some(i) => {
                if !i.mounts.contains(&vm.volume()) {
                    return Err(err("コンテナのマウントが定義と一致しません。中止しました"));
                }
                Ok(())
            }
            None => {
                let a = run_args(vm);
                let a: Vec<&str> = a.iter().map(String::as_str).collect();
                check(self.wsl.docker(&a)?, "docker run").map(|_| ())
            }
        }
    }

    /// Start (or restore from the definition and start).
    pub fn start(&self, vm: &ContainerVm) -> io::Result<()> {
        let _busy = BusyGuard::take(&vm.id)?;
        self.ensure(vm)?;
        match self.owned_container(vm)? {
            Some(i) if i.running => Ok(()),
            _ => check(
                self.wsl.docker(&["start", &vm.container()])?,
                "docker start",
            )
            .map(|_| ()),
        }
    }

    pub fn stop(&self, vm: &ContainerVm) -> io::Result<()> {
        match self.owned_container(vm)? {
            Some(i) if i.running => {
                check(self.wsl.docker(&["stop", &vm.container()])?, "docker stop").map(|_| ())
            }
            _ => Ok(()),
        }
    }

    /// Running state: `None` when the container does not exist (or is not ours).
    pub fn status(&self, vm: &ContainerVm) -> Option<bool> {
        self.inspect_container(vm)
            .ok()
            .flatten()
            .filter(|i| i.labels_ok)
            .map(|i| i.running)
    }

    fn other_users(&self, vm: &ContainerVm) -> io::Result<Vec<String>> {
        let filter = format!("volume={}", vm.volume());
        let out = check(
            self.wsl
                .docker(&["ps", "-a", "--filter", &filter, "--format", "{{.Names}}"])?,
            "docker ps",
        )?;
        Ok(out
            .stdout
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|n| !n.is_empty() && *n != vm.container())
            .collect())
    }

    fn remove_container(&self, vm: &ContainerVm) -> io::Result<()> {
        if self.owned_container(vm)?.is_some() {
            check(
                self.wsl.docker(&["rm", "-f", &vm.container()])?,
                "docker rm",
            )?;
        }
        Ok(())
    }

    fn remove_volume(&self, vm: &ContainerVm) -> io::Result<()> {
        match self.inspect_volume(vm)? {
            None => Ok(()),
            Some(false) => Err(err(
                "ボリュームが devman の管理下にありません。中止しました",
            )),
            Some(true) => {
                let users = self.other_users(vm)?;
                if !users.is_empty() {
                    return Err(err(format!(
                        "ボリュームを他のコンテナ（{}）も使っているため中止しました",
                        users.join(", ")
                    )));
                }
                check(
                    self.wsl.docker(&["volume", "rm", &vm.volume()])?,
                    "docker volume rm",
                )
                .map(|_| ())
            }
        }
    }

    /// Erase the device's data: remove the container and its volume, then
    /// create both again from the definition. After a failure part way,
    /// running it again (or starting) restores only what is missing.
    pub fn wipe(&self, vm: &ContainerVm) -> io::Result<()> {
        let _busy = BusyGuard::take(&vm.id)?;
        self.check_engine(vm)?;
        if let Some(i) = self.owned_container(vm)? {
            if i.mounts.iter().any(|m| *m != vm.volume()) {
                return Err(err("コンテナのマウントが定義と一致しません。中止しました"));
            }
        }
        // Check sharing before anything is removed.
        if self.inspect_volume(vm)? == Some(true) && !self.other_users(vm)?.is_empty() {
            return Err(err("ボリュームを他のコンテナも使っているため中止しました"));
        }
        self.remove_container(vm)?;
        self.remove_volume(vm)?;
        self.ensure(vm)
    }

    /// Create the container again from an edited definition (resolution,
    /// DPI, memory). The data volume is kept.
    pub fn recreate(&self, vm: &ContainerVm) -> io::Result<()> {
        let _busy = BusyGuard::take(&vm.id)?;
        vm.validate()?;
        self.check_engine(vm)?;
        self.remove_container(vm)?;
        self.ensure(vm)
    }

    /// Remove the container; with `with_data`, its volume too.
    pub fn delete(&self, vm: &ContainerVm, with_data: bool) -> io::Result<()> {
        let _busy = BusyGuard::take(&vm.id)?;
        self.check_engine(vm)?;
        self.remove_container(vm)?;
        if with_data {
            self.remove_volume(vm)?;
        }
        Ok(())
    }

    /// Last lines of the container's output.
    pub fn logs(&self, vm: &ContainerVm) -> io::Result<String> {
        self.owned_container(vm)?
            .ok_or_else(|| err("コンテナがありません"))?;
        let out = self
            .wsl
            .docker(&["logs", "--tail", "300", &vm.container()])?;
        Ok(format!("{}{}", out.stdout, out.stderr))
    }

    /// Running state of every devman container in one call:
    /// management id → running.
    pub fn states(&self) -> io::Result<std::collections::HashMap<String, bool>> {
        let filter = format!("label={LABEL_MANAGED}=1");
        let out = check(
            self.wsl.docker(&[
                "ps",
                "-a",
                "--filter",
                &filter,
                "--format",
                "{{.Names}}|{{.State}}|{{.Label \"devman.id\"}}",
            ])?,
            "docker ps",
        )?;
        Ok(parse_states(&out.stdout))
    }

    /// Size of the data volume (`docker system df -v`; slow, for details only).
    pub fn volume_size(&self, vm: &ContainerVm) -> io::Result<Option<String>> {
        let out = check(
            self.wsl.docker(&["system", "df", "-v"])?,
            "docker system df",
        )?;
        Ok(parse_volume_size(&out.stdout, &vm.volume()))
    }
}

/// `name|state|id` lines → management id → running (only `devman-` names).
pub fn parse_states(out: &str) -> std::collections::HashMap<String, bool> {
    out.lines()
        .filter_map(|l| {
            let mut p = l.trim().splitn(3, '|');
            let (name, state, id) = (p.next()?, p.next()?, p.next()?);
            (name.starts_with("devman-") && !id.is_empty())
                .then(|| (id.to_string(), state == "running"))
        })
        .collect()
}

/// Size column of a volume in `docker system df -v`.
pub fn parse_volume_size(out: &str, volume: &str) -> Option<String> {
    out.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        (it.next() == Some(volume)).then(|| it.last().map(str::to_string))?
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;

    pub fn sample() -> ContainerVm {
        ContainerVm {
            name: "r16".into(),
            id: "0123abcd".into(),
            distro: "Ubuntu".into(),
            engine: "ENGINE1".into(),
            image: "devman/redroid-arm:36-7".into(),
            port: 5601,
            width: 1080,
            height: 2400,
            dpi: 420,
            memory_mb: 4096,
            translation: true,
            binfmt: false,
            props: vec![
                (
                    "ro.dalvik.vm.native.bridge".into(),
                    "libndk_translation.so".into(),
                ),
                ("ro.enable.native.bridge.exec".into(), "1".into()),
            ],
        }
    }

    /// Fake Docker inside WSL: containers and volumes with labels.
    #[derive(Default)]
    pub struct FakeDocker {
        pub calls: Mutex<Vec<String>>,
        pub volumes: Mutex<BTreeMap<String, String>>,
        pub containers: Mutex<BTreeMap<String, (String, bool, String)>>,
        pub engine: String,
        pub fail_on: Mutex<Option<String>>,
    }

    impl CommandRunner for FakeDocker {
        fn run_with_input(&self, _: &Path, args: &[String], _: &str) -> io::Result<Output> {
            let line = args.join(" ");
            self.calls.lock().unwrap().push(line.clone());
            let ok = |s: &str| {
                Ok(Output {
                    status: 0,
                    stdout: s.into(),
                    stderr: String::new(),
                })
            };
            let fail = |s: &str| {
                Ok(Output {
                    status: 1,
                    stdout: String::new(),
                    stderr: s.into(),
                })
            };
            if let Some(f) = self.fail_on.lock().unwrap().as_ref() {
                if line.contains(f.as_str()) {
                    return fail("injected failure");
                }
            }
            let a: Vec<&str> = args.iter().skip(3).map(String::as_str).collect();
            let label = |a: &[&str]| -> String {
                let mut m = serde_json::Map::new();
                for w in a.windows(2) {
                    if w[0] == "--label" {
                        let (k, v) = w[1].split_once('=').unwrap();
                        m.insert(k.into(), json!(v));
                    }
                }
                Value::Object(m).to_string()
            };
            match a.as_slice() {
                ["docker", "info", ..] => ok(&format!("{}\n", self.engine)),
                ["docker", "volume", "inspect", .., name] => {
                    match self.volumes.lock().unwrap().get(*name) {
                        Some(l) => ok(l),
                        None => fail("Error: No such volume"),
                    }
                }
                ["docker", "volume", "create", rest @ ..] => {
                    let name = rest.last().unwrap();
                    self.volumes
                        .lock()
                        .unwrap()
                        .entry(name.to_string())
                        .or_insert_with(|| label(rest));
                    ok(name)
                }
                ["docker", "volume", "rm", name] => {
                    self.volumes.lock().unwrap().remove(*name);
                    ok(name)
                }
                ["docker", "container", "inspect", .., name] => {
                    match self.containers.lock().unwrap().get(*name) {
                        Some((l, r, m)) => ok(&format!("{l}|{r}|{m};")),
                        None => fail("Error: No such container"),
                    }
                }
                ["docker", "run", rest @ ..] => {
                    let name = rest[rest.iter().position(|x| *x == "--name").unwrap() + 1];
                    let vol = rest[rest.iter().position(|x| *x == "-v").unwrap() + 1]
                        .split(':')
                        .next()
                        .unwrap();
                    self.containers
                        .lock()
                        .unwrap()
                        .insert(name.into(), (label(rest), true, vol.into()));
                    ok("cid")
                }
                ["docker", "start", name] => {
                    if let Some(c) = self.containers.lock().unwrap().get_mut(*name) {
                        c.1 = true;
                    }
                    ok(name)
                }
                ["docker", "stop", name] => {
                    if let Some(c) = self.containers.lock().unwrap().get_mut(*name) {
                        c.1 = false;
                    }
                    ok(name)
                }
                ["docker", "rm", "-f", name] => {
                    self.containers.lock().unwrap().remove(*name);
                    ok(name)
                }
                ["docker", "ps", "-a", "--filter", f, ..] => {
                    let vol = f.trim_start_matches("volume=");
                    let names: Vec<String> = self
                        .containers
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(_, (_, _, m))| m == vol)
                        .map(|(n, _)| n.clone())
                        .collect();
                    ok(&names.join("\n"))
                }
                _ => ok(""),
            }
        }
        fn run_streaming(
            &self,
            _: &Path,
            _: &[String],
            _: &mut dyn FnMut(&str),
        ) -> io::Result<i32> {
            Ok(0)
        }
        fn spawn_detached(&self, _: &Path, _: &[String], _: Option<&Path>) -> io::Result<()> {
            Ok(())
        }
    }

    pub fn ops(d: &FakeDocker) -> ContainerOps<'_> {
        ContainerOps {
            wsl: Wsl {
                runner: d,
                exe: PathBuf::from("wsl.exe"),
                distro: "Ubuntu".into(),
            },
        }
    }

    fn docker(engine: &str) -> FakeDocker {
        FakeDocker {
            engine: engine.into(),
            ..FakeDocker::default()
        }
    }

    #[test]
    fn run_args_are_safe() {
        let a = run_args(&sample()).join(" ");
        assert!(a.starts_with("run -d --privileged --name devman-r16 --label devman.managed=1 --label devman.id=0123abcd"));
        assert!(a.contains("-v devman-r16-data:/data -p 127.0.0.1:5601:5555 --memory 4096m devman/redroid-arm:36-7"));
        assert!(a.contains("androidboot.redroid_gpu_mode=guest"));
        assert!(a.contains("ro.dalvik.vm.native.bridge=libndk_translation.so"));
        // binfmt_misc stays off unless chosen, even if the image said otherwise.
        assert!(a.contains("ro.enable.native.bridge.exec=0"));
        let mut on = sample();
        on.binfmt = true;
        assert!(run_args(&on)
            .join(" ")
            .contains("ro.enable.native.bridge.exec=1"));
        // Without translation the ABI list drops ARM.
        let mut plain = sample();
        plain.translation = false;
        plain.props.clear();
        assert!(run_args(&plain)
            .join(" ")
            .contains("ro.product.cpu.abilist=x86_64,x86"));
        assert_eq!(
            volume_create_args(&sample()).join(" "),
            "volume create --label devman.managed=1 --label devman.id=0123abcd devman-r16-data"
        );
    }

    #[test]
    fn validation_and_json() {
        let vm = sample();
        assert_eq!(ContainerVm::from_json(&vm.to_json()).unwrap(), vm);
        for bad in ["a b", "../x", "", "x;rm"] {
            let mut v = sample();
            v.name = bad.into();
            assert!(v.validate().is_err(), "{bad}");
        }
        let mut v = sample();
        v.image = "--privileged".into();
        assert!(v.validate().is_err());
        assert!(!valid_prop("ro.x", "a b"));
        assert!(!valid_prop("persist.x", "1"));
        assert!(!valid_prop("ro.x", "$(id)"));
        assert_eq!(decode_wsl("U\0b\0u\0n\0t\0u\0"), "Ubuntu");
        assert!(labels_match(
            r#"{"devman.managed":"1","devman.id":"0123abcd"}"#,
            "0123abcd"
        ));
        assert!(!labels_match(r#"{"devman.managed":"1"}"#, "0123abcd"));
        assert!(!labels_match("null", "0123abcd"));
        assert_eq!(new_id().len(), 16);
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn ensure_creates_labelled_resources_and_refuses_strangers() {
        let d = docker("ENGINE1");
        let o = ops(&d);
        let vm = sample();
        o.ensure(&vm).unwrap();
        let calls = d.calls.lock().unwrap().clone();
        assert!(calls
            .iter()
            .any(|c| c.contains("-d Ubuntu -e docker volume create --label devman.managed=1")));
        assert_eq!(o.status(&vm), Some(true));
        // Idempotent.
        o.ensure(&vm).unwrap();

        // Someone else's volume with the same name: refused, data kept.
        let d2 = docker("ENGINE1");
        d2.volumes.lock().unwrap().insert(vm.volume(), "{}".into());
        assert!(ops(&d2)
            .ensure(&vm)
            .unwrap_err()
            .to_string()
            .contains("管理下にありません"));
        assert!(d2.volumes.lock().unwrap().contains_key(&vm.volume()));
        assert!(d2.containers.lock().unwrap().is_empty());

        // Another engine (context switched): refused.
        let d3 = docker("OTHER");
        assert!(ops(&d3).ensure(&vm).is_err());
    }

    #[test]
    fn wipe_recreates_and_recovers() {
        let d = docker("ENGINE1");
        let o = ops(&d);
        // Own id: the busy set is shared with tests running in parallel.
        let vm = ContainerVm {
            id: "11110000".into(),
            ..sample()
        };
        o.ensure(&vm).unwrap();
        o.stop(&vm).unwrap();
        assert_eq!(o.status(&vm), Some(false));
        o.wipe(&vm).unwrap();
        let calls = d.calls.lock().unwrap().clone();
        let pos = |s: &str| calls.iter().rposition(|c| c.contains(s)).unwrap();
        // Stopped containers are removed before the volume.
        assert!(pos("rm -f devman-r16") < pos("volume rm devman-r16-data"));
        assert_eq!(o.status(&vm), Some(true));

        // Failure after the volume is gone: running again restores only what is missing.
        *d.fail_on.lock().unwrap() = Some("docker run".into());
        assert!(o.wipe(&vm).is_err());
        assert!(d.volumes.lock().unwrap().contains_key(&vm.volume()));
        assert!(d.containers.lock().unwrap().is_empty());
        *d.fail_on.lock().unwrap() = None;
        let n = d.calls.lock().unwrap().len();
        o.start(&vm).unwrap();
        let later: Vec<String> = d.calls.lock().unwrap()[n..].to_vec();
        assert!(
            !later.iter().any(|c| c.contains("volume create")),
            "volume kept: {later:?}"
        );
        assert!(later.iter().any(|c| c.contains("docker run")));

        // Shared volume: wipe refused before anything is removed.
        d.containers
            .lock()
            .unwrap()
            .insert("other".into(), ("{}".into(), false, vm.volume()));
        assert!(o
            .wipe(&vm)
            .unwrap_err()
            .to_string()
            .contains("他のコンテナ"));
        assert!(d.containers.lock().unwrap().contains_key(&vm.container()));
    }

    #[test]
    fn delete_keeps_or_removes_data() {
        let d = docker("ENGINE1");
        let o = ops(&d);
        // Own id: the busy set is shared with tests running in parallel.
        let vm = ContainerVm {
            id: "22220000".into(),
            ..sample()
        };
        o.ensure(&vm).unwrap();
        o.delete(&vm, false).unwrap();
        assert!(d.containers.lock().unwrap().is_empty());
        assert!(d.volumes.lock().unwrap().contains_key(&vm.volume()));
        o.ensure(&vm).unwrap();
        o.delete(&vm, true).unwrap();
        assert!(d.volumes.lock().unwrap().is_empty());
        // Someone else's container with our name is never removed.
        d.containers
            .lock()
            .unwrap()
            .insert(vm.container(), ("{}".into(), true, String::new()));
        assert!(o.delete(&vm, false).is_err());
        assert!(d.containers.lock().unwrap().contains_key(&vm.container()));
    }

    #[test]
    fn recreate_keeps_the_volume() {
        let d = docker("ENGINE1");
        let o = ops(&d);
        let mut vm = sample();
        // Own id: the busy set is shared with tests running in parallel.
        vm.id = "abcd1234".into();
        o.ensure(&vm).unwrap();
        vm.width = 720;
        o.recreate(&vm).unwrap();
        let calls = d.calls.lock().unwrap().clone();
        assert!(calls.iter().any(|c| c.contains("redroid_width=720")));
        assert!(!calls.iter().any(|c| c.contains("volume rm")));
        assert!(d.volumes.lock().unwrap().contains_key(&vm.volume()));
    }

    #[test]
    fn one_operation_at_a_time() {
        let g = BusyGuard::take("abc").unwrap();
        assert!(BusyGuard::take("abc").is_err());
        drop(g);
        BusyGuard::take("abc").unwrap();
    }

    #[test]
    fn repo_and_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ContainerRepo::new(dir.path());
        repo.add(&sample()).unwrap();
        assert!(repo.add(&sample()).is_err());
        assert_eq!(repo.load("r16").unwrap(), sample());
        assert_eq!(repo.list().len(), 1);
        assert_ne!(repo.next_port(), 5601);
        repo.remove("r16").unwrap();
        assert!(repo.list().is_empty());
        let df = "Local Volumes space usage:\n\nVOLUME NAME        LINKS     SIZE\ndevman-r16-data    1         2.1GB\nother              0         0B\n";
        assert_eq!(
            parse_volume_size(df, "devman-r16-data").as_deref(),
            Some("2.1GB")
        );
        assert_eq!(parse_volume_size(df, "nope"), None);
        let s = parse_states("devman-r16|running|0123abcd\ndevman-x|exited|ff\nother|running|aa\ndevman-y|running|\n");
        assert_eq!(s.len(), 2);
        assert_eq!(s.get("0123abcd"), Some(&true));
        assert_eq!(s.get("ff"), Some(&false));
    }
}

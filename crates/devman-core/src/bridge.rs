//! High-level operations built on the SDK command-line tools.
//!
//! The GUI depends only on the traits here so the implementation can be
//! swapped (e.g. a gRPC based one) without touching the UI.

use crate::adb::{parse_adb_devices, parse_avd_name, AdbDevice};
use crate::avd::{Avd, AvdHome};
use crate::runner::{CommandRunner, Output};
use crate::sdk::{Diagnostics, Tool};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    pub cold_boot: bool,
    pub wipe_data: bool,
    /// Boot from a named snapshot.
    pub snapshot: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualDevice {
    pub avd: Avd,
    /// `emulator-XXXX` serial when running.
    pub running_serial: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceDefinition {
    pub id: String,
    pub name: String,
    pub oem: String,
    pub tag: String,
}

impl DeviceDefinition {
    pub fn form_factor(&self) -> crate::avd::FormFactor {
        let tag = Some(self.tag.as_str()).filter(|t| !t.is_empty());
        crate::avd::FormFactor::classify(tag, &format!("{} {}", self.id, self.name))
    }
}

/// Properties read from a connected device via `adb shell getprop`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceProps {
    pub manufacturer: String,
    pub model: String,
    pub release: String,
    pub sdk: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemImage {
    /// e.g. `system-images;android-34;google_apis;x86_64`
    pub package: String,
    pub api: String,
    pub tag: String,
    pub abi: String,
    pub description: String,
    pub installed: bool,
}

impl SystemImage {
    /// Human readable target, e.g. `Google Play`.
    pub fn target_label(&self) -> String {
        match self.tag.as_str() {
            "default" => "Android Open Source Project".into(),
            "google_apis" => "Google APIs".into(),
            "google_apis_playstore" => "Google Play".into(),
            "android-tv" => "Android TV".into(),
            "google-tv" => "Google TV".into(),
            "android-wear" => "Wear OS".into(),
            "android-automotive" => "Automotive".into(),
            "android-desktop" => "Desktop".into(),
            "google-xr" => "Android XR".into(),
            t => t.to_string(),
        }
    }

    /// Whether this image suits devices of the given form factor.
    pub fn suits(&self, f: crate::avd::FormFactor) -> bool {
        use crate::avd::FormFactor as F;
        let t = self.tag.as_str();
        match f {
            F::Tv => t.contains("tv"),
            F::Wear => t.contains("wear"),
            F::Automotive => t.contains("automotive"),
            F::Desktop => t.contains("desktop"),
            F::Xr => t.contains("xr"),
            F::Phone | F::Tablet => {
                !(t.contains("tv")
                    || t.contains("wear")
                    || t.contains("automotive")
                    || t.contains("desktop")
                    || t.contains("xr"))
            }
        }
    }

    /// Stable release like `34` or `37.2` (no canary/beta/codename suffix).
    pub fn is_stable(&self) -> bool {
        !self.api.is_empty()
            && self.api.chars().all(|c| c.is_ascii_digit() || c == '.')
            && !self.api.starts_with('.')
            && !self.api.ends_with('.')
    }

    /// Sort key: `major * 1000 + minor`; codenames sort as newest.
    pub fn api_sort_key(&self) -> u64 {
        if !self.is_stable() {
            return u64::MAX;
        }
        let mut it = self.api.split('.');
        let major: u64 = it.next().and_then(|m| m.parse().ok()).unwrap_or(0);
        let minor: u64 = it.next().and_then(|m| m.parse().ok()).unwrap_or(0);
        major * 1000 + minor
    }

    /// Numeric API (codenames sort as newest).
    pub fn api_number(&self) -> u32 {
        self.api.parse().unwrap_or(u32::MAX)
    }
}

/// ABIs the host CPU can run, best first.
pub fn runnable_abis(host_abi: &str) -> &'static [&'static str] {
    match host_abi {
        "x86_64" => &["x86_64", "x86"],
        "arm64-v8a" => &["arm64-v8a"],
        _ => &[],
    }
}

/// Indices of the images to show on the "Recommended" tab, newest API first:
/// runnable on the host CPU (see `runnable_abis`; 64-bit preferred) and form factor, stable (numeric) API levels
/// only, standard tags, limited to the newest few API levels. Falls back to
/// progressively looser criteria so the tab is never needlessly empty.
pub fn recommended_images(
    images: &[SystemImage],
    form: crate::avd::FormFactor,
    host_abi: &str,
) -> Vec<usize> {
    const KEEP_APIS: usize = 8;
    let standard = |t: &str| {
        matches!(
            t,
            "google_apis"
                | "google_apis_playstore"
                | "android-tv"
                | "google-tv"
                | "android-wear"
                | "android-automotive"
                | "android-desktop"
                | "default"
        )
    };
    let abis = runnable_abis(host_abi);
    let attempts: [&dyn Fn(&SystemImage) -> bool; 3] = [
        &|i| abis.contains(&i.abi.as_str()) && i.suits(form) && i.is_stable() && standard(&i.tag),
        &|i| abis.contains(&i.abi.as_str()) && i.suits(form) && i.is_stable(),
        &|i| i.suits(form) && i.is_stable(),
    ];
    for pred in attempts {
        let mut idx: Vec<usize> = (0..images.len()).filter(|&n| pred(&images[n])).collect();
        if idx.is_empty() {
            continue;
        }
        let rank = |n: usize| {
            abis.iter()
                .position(|a| *a == images[n].abi)
                .unwrap_or(usize::MAX)
        };
        idx.sort_by_key(|&n| {
            (
                std::cmp::Reverse(images[n].api_sort_key()),
                images[n].tag.clone(),
                rank(n),
            )
        });
        // Same API + tag offered in several ABIs: keep the best one.
        idx.dedup_by(|b, a| images[*a].api == images[*b].api && images[*a].tag == images[*b].tag);
        let mut apis: Vec<u64> = idx.iter().map(|&n| images[n].api_sort_key()).collect();
        apis.dedup();
        apis.truncate(KEEP_APIS);
        idx.retain(|&n| apis.contains(&images[n].api_sort_key()));
        return idx;
    }
    vec![]
}

pub trait AvdRepository {
    fn list_avds(&self) -> io::Result<Vec<Avd>>;
    fn delete_avd(&self, name: &str) -> io::Result<()>;
    fn duplicate_avd(&self, src: &str, dst: &str) -> io::Result<Avd>;
    fn update_avd_config(&self, name: &str, updates: &BTreeMap<String, String>) -> io::Result<()>;
    fn list_snapshots(&self, name: &str) -> io::Result<Vec<String>>;
    fn delete_snapshot(&self, name: &str, snapshot: &str) -> io::Result<()>;
    fn create_avd(&self, name: &str, image_package: &str, device_id: &str) -> io::Result<String>;
    fn list_device_definitions(&self) -> io::Result<Vec<DeviceDefinition>>;
}

pub trait DeviceBridge {
    fn list_devices(&self) -> io::Result<Vec<AdbDevice>>;
    fn list_virtual(&self) -> io::Result<Vec<VirtualDevice>>;
    fn launch(&self, avd_name: &str, opts: &LaunchOptions) -> io::Result<()>;
    fn stop(&self, serial: &str) -> io::Result<()>;
    fn pair(&self, host_port: &str, code: &str) -> io::Result<String>;
    fn connect(&self, host_port: &str) -> io::Result<String>;
    fn disconnect(&self, serial: &str) -> io::Result<String>;
    fn device_props(&self, serial: &str) -> io::Result<DeviceProps>;
    /// Path of the log file written for the last launch of `avd_name`.
    fn log_path(&self, avd_name: &str) -> PathBuf;
}

pub trait ImageCatalog {
    fn list_images(&self) -> io::Result<Vec<SystemImage>>;
    fn install_image(&self, package: &str, on_line: &mut dyn FnMut(&str)) -> io::Result<()>;
}

pub struct SdkBridge {
    pub diag: Diagnostics,
    pub avd_home: AvdHome,
    pub log_dir: PathBuf,
    runner: Arc<dyn CommandRunner>,
    /// Limit for the SDK and AVD folders together in bytes, 0 = unlimited.
    /// Shared with rebuilt bridges.
    size_limit: Arc<AtomicU64>,
    /// Keep raw tool output (e.g. `sdkmanager --list`) in `log_dir`.
    raw_logs: Arc<AtomicBool>,
}

impl SdkBridge {
    pub fn new(diag: Diagnostics, log_dir: PathBuf, runner: Arc<dyn CommandRunner>) -> Self {
        let avd_home = AvdHome::new(diag.avd_home.clone().unwrap_or_default());
        Self {
            diag,
            avd_home,
            log_dir,
            runner,
            size_limit: Arc::default(),
            raw_logs: Arc::default(),
        }
    }

    /// Same configuration with fresh diagnostics (e.g. after installing the SDK).
    pub fn rebuild(&self, diag: Diagnostics) -> Self {
        Self {
            size_limit: self.size_limit.clone(),
            raw_logs: self.raw_logs.clone(),
            ..Self::new(diag, self.log_dir.clone(), self.runner.clone())
        }
    }

    /// Upper bound for the SDK and AVD folders together (`None` = unlimited).
    pub fn set_size_limit(&self, limit: Option<u64>) {
        self.size_limit.store(limit.unwrap_or(0), Ordering::Relaxed);
    }

    pub fn size_limit(&self) -> Option<u64> {
        Some(self.size_limit.load(Ordering::Relaxed)).filter(|&l| l > 0)
    }

    /// Folders that count toward the size limit: the SDK and the AVD home.
    pub fn counted_dirs(&self) -> Vec<PathBuf> {
        self.diag
            .sdk
            .iter()
            .map(|s| s.path.clone())
            .chain(std::iter::once(self.avd_home.root.clone()))
            .collect()
    }

    /// Current size of each counted folder.
    pub fn disk_usage(&self) -> Vec<(PathBuf, u64)> {
        let dirs = self.counted_dirs();
        crate::settings::folder_sizes(&dirs.iter().map(PathBuf::as_path).collect::<Vec<_>>())
    }

    /// Fail if adding `extra` bytes would exceed the size limit (with
    /// `extra == 0`: if the folders are already over it).
    pub fn ensure_room(&self, extra: u64) -> io::Result<()> {
        let dirs = self.counted_dirs();
        let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
        match self.size_limit() {
            Some(limit) => crate::settings::SizeBudget::measure(&dirs, limit).check(extra),
            None => Ok(()),
        }
    }

    pub fn set_raw_logs(&self, on: bool) {
        self.raw_logs.store(on, Ordering::Relaxed);
    }

    fn tool(&self, tool: Tool) -> io::Result<&Path> {
        self.diag
            .tool(tool)
            .ok_or_else(|| err(format!("{} が見つかりません", tool.name())))
    }

    fn adb(&self, args: &[&str]) -> io::Result<Output> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        self.runner.run(self.tool(Tool::Adb)?, &args)
    }

    fn cmdline(&self, tool: Tool, args: &[&str]) -> io::Result<Output> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        self.runner.run(self.tool(tool)?, &args)
    }

    fn check(out: Output, what: &str) -> io::Result<Output> {
        if out.success() {
            Ok(out)
        } else {
            // Combine both streams: some tools (avdmanager) print only "null" on
            // stderr and the real reason on stdout.
            let tail: Vec<&str> = out
                .stdout
                .lines()
                .chain(out.stderr.lines())
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            let from = tail.len().saturating_sub(5);
            let detail = if tail.is_empty() {
                format!("終了コード {}", out.status)
            } else {
                tail[from..].join(" / ")
            };
            Err(err(format!(
                "{what} 失敗: {detail}（詳細は devman.log を参照）"
            )))
        }
    }
}

impl AvdRepository for SdkBridge {
    fn list_avds(&self) -> io::Result<Vec<Avd>> {
        self.avd_home.list()
    }
    fn delete_avd(&self, name: &str) -> io::Result<()> {
        self.avd_home.delete(name)
    }
    fn duplicate_avd(&self, src: &str, dst: &str) -> io::Result<Avd> {
        // The copy needs as much room as the original takes now.
        let size = crate::settings::dir_size(&self.avd_home.load(src)?.dir);
        self.ensure_room(size)?;
        self.avd_home.duplicate(src, dst)
    }
    fn update_avd_config(&self, name: &str, updates: &BTreeMap<String, String>) -> io::Result<()> {
        self.avd_home.update_config(name, updates)
    }
    fn list_snapshots(&self, name: &str) -> io::Result<Vec<String>> {
        self.avd_home.snapshots(name)
    }
    fn delete_snapshot(&self, name: &str, snapshot: &str) -> io::Result<()> {
        self.avd_home.delete_snapshot(name, snapshot)
    }

    fn create_avd(&self, name: &str, image_package: &str, device_id: &str) -> io::Result<String> {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Err(err("AVD 名は英数字・_ - . のみ使用できます"));
        }
        let mut args = vec!["create", "avd", "-n", name, "-k", image_package];
        if !device_id.is_empty() {
            args.extend(["-d", device_id]);
        }
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        // avdmanager fails obscurely (NPE → "null") when the AVD directory is missing.
        if let Some(dir) = &self.diag.avd_home {
            let _ = std::fs::create_dir_all(dir);
        }
        // avdmanager asks about a custom hardware profile; answer "no".
        let out = self
            .runner
            .run_with_input(self.tool(Tool::AvdManager)?, &args, "no\n")?;
        let out = Self::check(out, "AVD 作成")?;
        Ok(out.stdout)
    }

    fn list_device_definitions(&self) -> io::Result<Vec<DeviceDefinition>> {
        let out = Self::check(
            self.cmdline(Tool::AvdManager, &["list", "device"])?,
            "device 一覧取得",
        )?;
        Ok(parse_device_definitions(&out.stdout))
    }
}

impl DeviceBridge for SdkBridge {
    fn list_devices(&self) -> io::Result<Vec<AdbDevice>> {
        let out = Self::check(self.adb(&["devices", "-l"])?, "adb devices")?;
        Ok(parse_adb_devices(&out.stdout))
    }

    fn list_virtual(&self) -> io::Result<Vec<VirtualDevice>> {
        let avds = self.avd_home.list()?;
        // adb may be missing; still show the AVDs as stopped.
        let running: Vec<(String, String)> = match self.list_devices() {
            Ok(devs) => devs
                .into_iter()
                .filter(|d| d.is_emulator() && d.raw_state == "device")
                .filter_map(|d| {
                    let out = self.adb(&["-s", &d.serial, "emu", "avd", "name"]).ok()?;
                    Some((d.serial, parse_avd_name(&out.stdout)?))
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        Ok(avds
            .into_iter()
            .map(|avd| {
                let running_serial = running
                    .iter()
                    .find(|(_, n)| *n == avd.name)
                    .map(|(s, _)| s.clone());
                VirtualDevice {
                    avd,
                    running_serial,
                }
            })
            .collect())
    }

    fn launch(&self, avd_name: &str, opts: &LaunchOptions) -> io::Result<()> {
        self.avd_home.load(avd_name)?; // validates the name
                                       // A running emulator grows its disk images; do not start one when the
                                       // folders are already over the limit.
        self.ensure_room(0)?;
        let emu = self.tool(Tool::Emulator)?;
        let args = build_launch_args(avd_name, opts);
        self.runner
            .spawn_detached(emu, &args, Some(&self.log_path(avd_name)))
    }

    fn stop(&self, serial: &str) -> io::Result<()> {
        Self::check(self.adb(&["-s", serial, "emu", "kill"])?, "emulator 停止").map(|_| ())
    }

    fn pair(&self, host_port: &str, code: &str) -> io::Result<String> {
        let out = Self::check(self.adb(&["pair", host_port, code])?, "adb pair")?;
        Ok(out.stdout.trim().to_string())
    }

    fn connect(&self, host_port: &str) -> io::Result<String> {
        let out = Self::check(self.adb(&["connect", host_port])?, "adb connect")?;
        Ok(out.stdout.trim().to_string())
    }

    fn disconnect(&self, serial: &str) -> io::Result<String> {
        let out = Self::check(self.adb(&["disconnect", serial])?, "adb disconnect")?;
        Ok(out.stdout.trim().to_string())
    }

    fn device_props(&self, serial: &str) -> io::Result<DeviceProps> {
        let get = |key: &str| -> String {
            self.adb(&["-s", serial, "shell", "getprop", key])
                .map(|o| o.stdout.trim().to_string())
                .unwrap_or_default()
        };
        Ok(DeviceProps {
            manufacturer: get("ro.product.manufacturer"),
            model: get("ro.product.model"),
            release: get("ro.build.version.release"),
            sdk: get("ro.build.version.sdk"),
        })
    }

    fn log_path(&self, avd_name: &str) -> PathBuf {
        let safe: String = avd_name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || matches!(c, '_' | '-' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.log_dir.join(format!("{safe}.log"))
    }
}

impl SdkBridge {
    /// Whether `system-images;<api>;<tag>;<abi>` is already present in the SDK.
    pub fn image_installed(&self, package: &str) -> bool {
        let parts: Vec<&str> = package.split(';').collect();
        match (&self.diag.sdk, parts.as_slice()) {
            (Some(sdk), ["system-images", api, tag, abi]) => sdk
                .path
                .join("system-images")
                .join(api)
                .join(tag)
                .join(abi)
                .join("package.xml")
                .is_file(),
            _ => false,
        }
    }

    /// `sdkmanager --list` with its output (repository fetch progress) streamed
    /// line by line, so a slow or stuck download is visible to the user.
    pub fn list_images_streaming(
        &self,
        on_line: &mut dyn FnMut(&str),
    ) -> io::Result<Vec<SystemImage>> {
        let tool = self.tool(Tool::SdkManager)?;
        let mut args = Vec::new();
        if let Some(sdk) = &self.diag.sdk {
            args.push(format!("--sdk_root={}", sdk.path.display()));
        }
        args.push("--list".to_string());
        let mut all = String::new();
        let code = self.runner.run_streaming(tool, &args, &mut |l| {
            all.push_str(l);
            all.push('\n');
            on_line(l);
        })?;
        // Keep the raw output for diagnosing parse problems (only with logging on).
        if self.raw_logs.load(Ordering::Relaxed) {
            let _ = std::fs::create_dir_all(&self.log_dir);
            let _ = std::fs::write(self.log_dir.join("sdkmanager-list.log"), &all);
        }
        if code != 0 {
            let last = all
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            return Err(err(format!(
                "sdkmanager --list 失敗 (終了コード {code}): {}",
                last.trim()
            )));
        }
        Ok(parse_sdkmanager_images(&all))
    }
}

impl ImageCatalog for SdkBridge {
    fn list_images(&self) -> io::Result<Vec<SystemImage>> {
        self.list_images_streaming(&mut |_| {})
    }

    fn install_image(&self, package: &str, on_line: &mut dyn FnMut(&str)) -> io::Result<()> {
        self.install_image_reserving(package, 0, on_line)
    }
}

impl SdkBridge {
    /// Install a system image, keeping `reserve` bytes free under the size
    /// limit for the AVD that will be created from it.
    pub fn install_image_reserving(
        &self,
        package: &str,
        reserve: u64,
        on_line: &mut dyn FnMut(&str),
    ) -> io::Result<()> {
        if !package.starts_with("system-images;") {
            return Err(err("system image 以外はインストールできません"));
        }
        let tool = self.tool(Tool::SdkManager)?;
        let dirs = self.counted_dirs();
        let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
        crate::installer::run_sdkmanager_limited(
            &*self.runner,
            tool,
            &dirs,
            &[package.to_string()],
            self.size_limit(),
            reserve,
            on_line,
        )
    }
}

/// Remove ANSI colour escapes (`ESC [ ... m`) from emulator log output.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                for n in chars.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Explain why an emulator exited early, from the start of its log. `None`
/// when the log shows no error (yet).
pub fn diagnose_emulator_log(log: &str) -> Option<String> {
    let text = strip_ansi(log);
    if text.contains("requires hardware acceleration")
        || text.contains("Virtualization extension is not supported")
    {
        return Some(
            "x86_64 エミュレーションにはハードウェア仮想化(Hyper-V / WHPX など)が必要ですが、この環境では使えません。\
             Windows Sandbox や仮想マシンの中では動作しないことがあります。実機の Windows で、仮想化を有効にして試してください。"
                .to_string(),
        );
    }
    text.lines()
        .map(str::trim)
        .find(|l| l.starts_with("ERROR") || l.starts_with("PANIC") || l.starts_with("FATAL"))
        .map(|l| format!("エミュレーターのエラー: {l}"))
}

pub fn build_launch_args(avd_name: &str, opts: &LaunchOptions) -> Vec<String> {
    let mut args = vec!["-avd".to_string(), avd_name.to_string()];
    if opts.cold_boot {
        args.push("-no-snapshot-load".into());
    }
    if opts.wipe_data {
        args.push("-wipe-data".into());
    }
    if let Some(s) = &opts.snapshot {
        args.push("-snapshot".into());
        args.push(s.clone());
    }
    args
}

/// Parse `avdmanager list device` (blocks separated by `----`).
pub fn parse_device_definitions(out: &str) -> Vec<DeviceDefinition> {
    #[derive(Default)]
    struct Cur {
        id: Option<String>,
        name: Option<String>,
        oem: String,
        tag: String,
    }
    fn flush(cur: &mut Cur, v: &mut Vec<DeviceDefinition>) {
        let c = std::mem::take(cur);
        if let Some(id) = c.id {
            let name = c.name.unwrap_or_else(|| id.clone());
            v.push(DeviceDefinition {
                id,
                name,
                oem: c.oem,
                tag: c.tag,
            });
        }
    }
    let mut v = Vec::new();
    let mut cur = Cur::default();
    for line in out.lines() {
        let t = line.trim();
        if t.starts_with("----") {
            flush(&mut cur, &mut v);
        } else if let Some(rest) = t.strip_prefix("id:") {
            flush(&mut cur, &mut v);
            // `3 or "pixel_7"` — use the quoted string id.
            cur.id = rest
                .split('"')
                .nth(1)
                .map(|s| s.to_string())
                .or_else(|| Some(rest.trim().to_string()));
        } else if let Some(rest) = t.strip_prefix("Name:") {
            cur.name = Some(rest.trim().to_string());
        } else if let Some(rest) = t.strip_prefix("OEM :") {
            cur.oem = rest.trim().to_string();
        } else if let Some(rest) = t.strip_prefix("Tag :") {
            cur.tag = rest.trim().to_string();
        }
    }
    flush(&mut cur, &mut v);
    v
}

/// Parse `sdkmanager --list`, keeping only `system-images` packages. Handles the
/// `path | version | description` table as well as the whitespace-aligned form
/// that uses `/` in paths (`system-images/android-34/google_apis/x86_64   1.0.0   Desc`).
pub fn parse_sdkmanager_images(out: &str) -> Vec<SystemImage> {
    let mut installed_section = false;
    let mut v: Vec<SystemImage> = Vec::new();
    for line in out.lines() {
        let t = line.trim();
        let lower = t.to_lowercase();
        if lower.starts_with("installed packages") {
            installed_section = true;
            continue;
        }
        if lower.starts_with("available packages") {
            installed_section = false;
            continue;
        }
        if lower.starts_with("available updates") {
            break;
        }
        let (path, description) = if t.contains('|') {
            let cells: Vec<&str> = t.split('|').map(|c| c.trim()).collect();
            (
                cells[0].to_string(),
                cells.get(2).copied().unwrap_or("").to_string(),
            )
        } else {
            let mut it = t.split_whitespace();
            let path = it.next().unwrap_or("").to_string();
            let _version = it.next();
            (path, it.collect::<Vec<_>>().join(" "))
        };
        let path = path.replace('/', ";");
        if !path.starts_with("system-images;") {
            continue;
        }
        let parts: Vec<&str> = path.split(';').collect();
        if parts.len() != 4 {
            continue;
        }
        if v.iter().any(|i| i.package == path) {
            continue;
        }
        v.push(SystemImage {
            api: parts[1].trim_start_matches("android-").to_string(),
            tag: parts[2].to_string(),
            abi: parts[3].to_string(),
            package: path,
            description,
            installed: installed_section,
        });
    }
    v
}

#[cfg(test)]
mod tests {
    #[test]
    fn images_match_form_factors() {
        use crate::avd::FormFactor as F;
        let img = |tag: &str| SystemImage {
            package: String::new(),
            api: "35".into(),
            tag: tag.into(),
            abi: "x86_64".into(),
            description: String::new(),
            installed: false,
        };
        assert!(img("google-xr").suits(F::Xr));
        assert!(!img("google-xr").suits(F::Phone));
        assert!(!img("google_apis_playstore").suits(F::Xr));
        assert!(img("google_apis_playstore").suits(F::Tablet));
        assert_eq!(img("google-xr").target_label(), "Android XR");
    }

    use super::*;
    use crate::sdk::Env;
    use std::sync::Mutex;

    #[test]
    fn parses_whitespace_table_with_lowercase_sections() {
        let out = "Installed packages:\nemulator    37.3.10    Android Emulator\nsystem-images/android-36/google_apis/x86_64    2.0.0    Google APIs Intel x86_64 Atom System Image\nAvailable packages:\nsystem-images/android-37.2/google_apis_playstore_ps16k/x86_64    7.0.0    16 KB Page Size Google Play\nsystem-images/android-CANARY/google_apis/x86_64    15.0.0    Canary\n";
        let v = parse_sdkmanager_images(out);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].package, "system-images;android-36;google_apis;x86_64");
        assert_eq!(
            v[0].description,
            "Google APIs Intel x86_64 Atom System Image"
        );
        assert!(v[0].installed && !v[1].installed && !v[2].installed);
        assert!(v[1].is_stable() && !v[2].is_stable());
        assert!(v[1].api_sort_key() > v[0].api_sort_key());
    }

    #[test]
    fn parses_path_form_and_bare_lines() {
        let out = "Available Packages:\n  system-images/android-35/google_apis/x86_64 | 1 | Google APIs\n  system-images;android-canary-20261104;google_apis_ps16k;x86_64\n";
        let v = parse_sdkmanager_images(out);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].tag, "google_apis");
        assert_eq!(v[1].api, "canary-20261104");
    }

    #[test]
    fn recommended_picks_newest_stable_host_images() {
        let mk = |api: &str, tag: &str, abi: &str| SystemImage {
            package: format!("system-images;android-{api};{tag};{abi}"),
            api: api.into(),
            tag: tag.into(),
            abi: abi.into(),
            description: String::new(),
            installed: false,
        };
        let imgs = vec![
            mk("canary-20261104", "google_apis", "x86_64"),
            mk("35", "google_apis_playstore", "x86_64"),
            mk("35", "google_apis", "arm64-v8a"),
            mk("34", "google_apis", "x86_64"),
            mk("33", "google_apis", "x86_64"),
            mk("32", "google_apis", "x86_64"),
            mk("31", "google_apis", "x86_64"),
            mk("35", "android-tv", "x86"),
            mk("35", "google_apis_playstore", "x86"),
        ];
        let r = recommended_images(&imgs, crate::avd::FormFactor::Phone, "x86_64");
        let apis: Vec<&str> = r.iter().map(|&i| imgs[i].api.as_str()).collect();
        assert_eq!(apis, ["35", "34", "33", "32", "31"]);
        assert!(
            r.iter().all(|&i| imgs[i].abi == "x86_64"),
            "32-bit duplicate dropped"
        );
        // Only unusual tags available: falls back instead of showing nothing.
        let odd = vec![mk("34", "google_apis_ps16k", "x86_64")];
        assert_eq!(
            recommended_images(&odd, crate::avd::FormFactor::Phone, "x86_64"),
            vec![0]
        );
    }

    #[test]
    fn diagnoses_emulator_failures() {
        let hw = "\u{1b}[0;39m\u{1b}[31mERROR        | x86_64 emulation currently requires hardware acceleration!\n";
        assert!(diagnose_emulator_log(hw)
            .unwrap()
            .contains("ハードウェア仮想化"));
        let other = "INFO | ok\nERROR        | Could not open disk\n";
        assert_eq!(
            diagnose_emulator_log(other).unwrap(),
            "エミュレーターのエラー: ERROR        | Could not open disk"
        );
        assert_eq!(diagnose_emulator_log("INFO | booting\n"), None);
    }

    #[derive(Default)]
    struct Mock {
        calls: Mutex<Vec<String>>,
        responses: Mutex<Vec<(String, Output)>>,
    }

    impl Mock {
        fn on(&self, needle: &str, stdout: &str, status: i32) {
            self.responses.lock().unwrap().push((
                needle.to_string(),
                Output {
                    status,
                    stdout: stdout.into(),
                    stderr: String::new(),
                },
            ));
        }
    }

    impl CommandRunner for Mock {
        fn run_with_input(
            &self,
            program: &Path,
            args: &[String],
            _input: &str,
        ) -> io::Result<Output> {
            let line = format!(
                "{} {}",
                program.file_name().unwrap().to_string_lossy(),
                args.join(" ")
            );
            self.calls.lock().unwrap().push(line.clone());
            let rs = self.responses.lock().unwrap();
            Ok(rs
                .iter()
                .find(|(n, _)| line.contains(n.as_str()))
                .map(|(_, o)| o.clone())
                .unwrap_or_default())
        }
        fn run_streaming(
            &self,
            program: &Path,
            args: &[String],
            on_line: &mut dyn FnMut(&str),
        ) -> io::Result<i32> {
            self.calls.lock().unwrap().push(format!(
                "stream {} {}",
                program.display(),
                args.join(" ")
            ));
            on_line("[=====] 100%");
            Ok(0)
        }
        fn spawn_detached(
            &self,
            program: &Path,
            args: &[String],
            log: Option<&Path>,
        ) -> io::Result<()> {
            self.calls.lock().unwrap().push(format!(
                "spawn {} {} log={}",
                program.file_name().unwrap().to_string_lossy(),
                args.join(" "),
                log.is_some()
            ));
            Ok(())
        }
    }

    fn fake_sdk(tag: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("devman-br-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sdk = base.join("sdk");
        for f in [
            "platform-tools/adb",
            "emulator/emulator",
            "cmdline-tools/latest/bin/avdmanager",
            "cmdline-tools/latest/bin/sdkmanager",
        ] {
            std::fs::create_dir_all(sdk.join(f).parent().unwrap()).unwrap();
            std::fs::write(sdk.join(f), "").unwrap();
        }
        let avd = base.join("avd");
        std::fs::create_dir_all(avd.join("Pixel_7.avd")).unwrap();
        std::fs::write(avd.join("Pixel_7.avd/config.ini"), "abi.type=x86_64\n").unwrap();
        std::fs::write(
            avd.join("Pixel_7.ini"),
            format!(
                "path={}\ntarget=android-34\n",
                avd.join("Pixel_7.avd").display()
            ),
        )
        .unwrap();
        (base, sdk)
    }

    fn bridge(tag: &str, mock: Arc<Mock>) -> (SdkBridge, PathBuf) {
        let (base, sdk) = fake_sdk(tag);
        let env = Env::for_test(
            &[("ANDROID_AVD_HOME", base.join("avd").to_str().unwrap())],
            Some("/h"),
            None,
        );
        let diag = Diagnostics::detect_for(Some(&sdk), &env, false);
        (SdkBridge::new(diag, base.join("logs"), mock), base)
    }

    #[test]
    fn virtual_list_marks_running() {
        let m = Arc::new(Mock::default());
        m.on(
            "devices -l",
            "List of devices attached\nemulator-5554 device product:x\n",
            0,
        );
        m.on("emu avd name", "Pixel_7\nOK\n", 0);
        let (b, base) = bridge("run", m);
        let v = b.list_virtual().unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].running_serial.as_deref(), Some("emulator-5554"));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn size_limit_covers_sdk_and_avds() {
        let m = Arc::new(Mock::default());
        let (b, base) = bridge("limit", m.clone());
        let used: u64 = b.disk_usage().iter().map(|(_, n)| n).sum();
        assert!(used > 0);
        // Unlimited by default.
        b.ensure_room(u64::MAX / 2).unwrap();

        // Room for exactly what is there now: nothing more fits.
        b.set_size_limit(Some(used));
        b.ensure_room(0).unwrap();
        assert!(b.ensure_room(1).is_err());
        // Copying an AVD needs its current size.
        let e = b.duplicate_avd("Pixel_7", "Copy").unwrap_err();
        assert!(e.to_string().contains("容量の上限"));
        assert!(!base.join("avd/Copy.avd").exists());

        // Already over the limit: no new emulator is started.
        b.set_size_limit(Some(used - 1));
        let opts = LaunchOptions::default();
        assert!(b.launch("Pixel_7", &opts).is_err());
        assert!(m.calls.lock().unwrap().is_empty());

        // Plenty of room again.
        b.set_size_limit(Some(used * 10));
        b.duplicate_avd("Pixel_7", "Copy").unwrap();
        b.launch("Pixel_7", &opts).unwrap();
        // The limit is kept by a rebuilt bridge.
        let rebuilt = b.rebuild(b.diag.clone());
        assert_eq!(rebuilt.size_limit(), Some(used * 10));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn launch_stop_pair() {
        let m = Arc::new(Mock::default());
        m.on("pair", "Successfully paired", 0);
        let (b, base) = bridge("launch", m.clone());
        b.launch(
            "Pixel_7",
            &LaunchOptions {
                cold_boot: true,
                wipe_data: true,
                snapshot: None,
            },
        )
        .unwrap();
        b.stop("emulator-5554").unwrap();
        assert_eq!(
            b.pair("1.2.3.4:5", "123456").unwrap(),
            "Successfully paired"
        );
        let calls = m.calls.lock().unwrap().clone();
        assert!(calls[0].contains("-avd Pixel_7 -no-snapshot-load -wipe-data log=true"));
        assert!(calls[1].contains("-s emulator-5554 emu kill"));
        assert!(b.launch("../evil", &LaunchOptions::default()).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn failure_surfaces_error_and_missing_tool() {
        let m = Arc::new(Mock::default());
        m.on("emu kill", "", 1);
        let (b, base) = bridge("fail", m);
        assert!(b.stop("emulator-5554").is_err());
        assert!(b.install_image("platform-tools", &mut |_| {}).is_err());
        let diag = Diagnostics::detect_for(Some(Path::new("/none")), &Env::default(), false);
        let b2 = SdkBridge::new(diag, PathBuf::new(), Arc::new(Mock::default()));
        assert!(b2.list_devices().is_err());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn parses_images_and_devices() {
        let sdkm = "Installed packages:\n  Path | Version | Description | Location\n  ------- | ------- | ------- | -------\n  platform-tools | 35 | Platform-Tools | platform-tools\n  system-images;android-34;google_apis;x86_64 | 14 | Google APIs Intel x86_64 Atom System Image | system-images/android-34/google_apis/x86_64\n\nAvailable Packages:\n  Path | Version | Description\n  ------- | ------- | -------\n  system-images;android-35;google_apis_playstore;arm64-v8a | 9 | Google Play ARM 64 v8a System Image\n  system-images;android-34;google_apis;x86_64 | 14 | Google APIs Intel x86_64 Atom System Image\n";
        let imgs = parse_sdkmanager_images(sdkm);
        assert_eq!(imgs.len(), 2);
        assert!(imgs[0].installed && imgs[0].api == "34" && imgs[0].abi == "x86_64");
        assert!(!imgs[1].installed && imgs[1].tag == "google_apis_playstore");

        let devs = "Available Android devices:\nid: 0 or \"tv_1080p\"\n    Name: Android TV (1080p)\n    OEM : Google\n---------\nid: 1 or \"pixel_7\"\n    Name: Pixel 7\n    OEM : Google\n";
        let d = parse_device_definitions(devs);
        assert_eq!(d.len(), 2);
        assert_eq!(
            d[1],
            DeviceDefinition {
                id: "pixel_7".into(),
                name: "Pixel 7".into(),
                oem: "Google".into(),
                tag: String::new()
            }
        );
        assert_eq!(d[0].form_factor(), crate::avd::FormFactor::Tv);
    }

    #[test]
    fn create_avd_validates_and_calls() {
        let m = Arc::new(Mock::default());
        let (b, base) = bridge("create", m.clone());
        assert!(b
            .create_avd(
                "bad/name",
                "system-images;android-34;google_apis;x86_64",
                "pixel_7"
            )
            .is_err());
        b.create_avd(
            "New_1",
            "system-images;android-34;google_apis;x86_64",
            "pixel_7",
        )
        .unwrap();
        assert!(m.calls.lock().unwrap()[0].contains(
            "create avd -n New_1 -k system-images;android-34;google_apis;x86_64 -d pixel_7"
        ));
        b.install_image("system-images;android-34;google_apis;x86_64", &mut |_| {})
            .unwrap();
        std::fs::remove_dir_all(base).unwrap();
    }
}

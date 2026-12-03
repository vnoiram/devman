//! Bluetooth for AVDs: the emulator's virtual controller (netsim) is bridged
//! to a dedicated USB Bluetooth dongle with Bumble's `bumble-hci-bridge`.
//!
//! ```text
//! guest BT stack ⇄ netsim ⇄ bumble-hci-bridge ⇄ USB dongle (WinUSB driver)
//!                   └ emulator -packet-streamer-endpoint 127.0.0.1:<port>
//! ```
//!
//! devman never changes drivers: replacing the dongle's driver (e.g. with
//! Zadig) is left to the user, with instructions. Bumble is installed into a
//! private venv with every package pinned by version and hash.

use crate::process::{self, ProcessId};
use crate::runner::CommandRunner;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Hash-pinned requirements (Bumble and all its dependencies).
pub const REQUIREMENTS: &str = include_str!("../assets/bumble-requirements.txt");
pub const BUMBLE_VERSION: &str = "0.0.236";
pub const BUMBLE_LICENSE: &str = "Bumble（Google、Apache License 2.0）と依存パッケージを PyPI（pypi.org）から取得し、\
データフォルダの bumble-venv に導入します。各パッケージはバージョンと SHA-256 ハッシュで固定されています。\n\
Bumble: https://github.com/google/bumble （Apache-2.0）。依存パッケージ（cryptography、grpcio、protobuf、libusb1、libusb-package、pyusb 等）はそれぞれのライセンスに従います。";
/// First emulator with `-packet-streamer-endpoint`.
pub const MIN_EMULATOR: [u32; 4] = [33, 1, 4, 0];

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// `33.1.4.0` style comparison; missing parts count as 0.
pub fn version_at_least(v: &str, min: &[u32]) -> bool {
    let parts: Vec<u32> = v
        .trim()
        .split('.')
        .map(|p| p.trim().parse().unwrap_or(0))
        .collect();
    for (i, m) in min.iter().enumerate() {
        let p = parts.get(i).copied().unwrap_or(0);
        if p != *m {
            return p > *m;
        }
    }
    true
}

/// `Python 3.12.1` → whether it is 3.12 or newer (the pinned Bumble
/// dependencies need 3.12).
pub fn python_version_ok(out: &str) -> bool {
    let v = out.trim().strip_prefix("Python ").unwrap_or("");
    let mut it = v.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    matches!((it.next(), it.next()), (Some(3), Some(m)) if m >= 12)
}

/// Candidate Python interpreters, absolute paths only (never the current
/// directory, never the Microsoft Store alias).
pub fn python_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if cfg!(windows) {
        for base in [
            std::env::var_os("LOCALAPPDATA")
                .map(|d| PathBuf::from(d).join("Programs").join("Python")),
            std::env::var_os("ProgramFiles").map(PathBuf::from),
        ]
        .into_iter()
        .flatten()
        {
            let mut found: Vec<PathBuf> = std::fs::read_dir(&base)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("Python3"))
                .map(|e| e.path().join("python.exe"))
                .filter(|p| p.is_file())
                .collect();
            // Newest first (Python313 before Python312).
            found.sort_by_key(|p| {
                let ver: u32 = p
                    .parent()
                    .and_then(|d| d.file_name())
                    .map(|n| {
                        n.to_string_lossy()
                            .chars()
                            .filter(char::is_ascii_digit)
                            .collect::<String>()
                    })
                    .and_then(|d| d.parse().ok())
                    .unwrap_or(0);
                std::cmp::Reverse(ver)
            });
            v.extend(found);
        }
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            if dir.is_absolute() && !dir.to_string_lossy().contains("WindowsApps") {
                let p = dir.join("python.exe");
                if p.is_file() {
                    v.push(p);
                }
            }
        }
    } else {
        for p in [
            "/usr/bin/python3",
            "/usr/local/bin/python3",
            "/opt/homebrew/bin/python3",
        ] {
            if Path::new(p).is_file() {
                v.push(PathBuf::from(p));
            }
        }
    }
    v.dedup();
    v
}

/// The first Python 3.12+ found.
pub fn find_python(runner: &dyn CommandRunner) -> Option<PathBuf> {
    python_candidates().into_iter().find(|p| {
        runner
            .run(p, &["--version".to_string()])
            .is_ok_and(|o| python_version_ok(&format!("{}{}", o.stdout, o.stderr)))
    })
}

/// Bumble's private environment under the data folder.
#[derive(Debug, Clone)]
pub struct BumbleEnv {
    pub venv: PathBuf,
}

impl BumbleEnv {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            venv: data_dir.join("bumble-venv"),
        }
    }

    fn bin(&self) -> PathBuf {
        if cfg!(windows) {
            self.venv.join("Scripts")
        } else {
            self.venv.join("bin")
        }
    }

    pub fn python(&self) -> PathBuf {
        self.bin().join(if cfg!(windows) {
            "python.exe"
        } else {
            "python"
        })
    }

    pub fn tool(&self, name: &str) -> PathBuf {
        self.bin().join(if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        })
    }

    pub fn installed(&self) -> bool {
        self.tool("bumble-hci-bridge").is_file() && self.tool("bumble-usb-probe").is_file()
    }

    /// Create the venv with `python` and install the pinned requirements.
    pub fn install(
        &self,
        runner: &dyn CommandRunner,
        python: &Path,
        on_line: &mut dyn FnMut(&str),
    ) -> io::Result<()> {
        let check = |code: i32, what: &str| {
            if code == 0 {
                Ok(())
            } else {
                Err(err(format!("{what} 失敗（終了コード {code}）")))
            }
        };
        on_line("Python の仮想環境を作成中…");
        let code = runner.run_streaming(
            python,
            &["-m".into(), "venv".into(), self.venv.display().to_string()],
            on_line,
        )?;
        check(code, "venv の作成")?;
        let req = self.venv.join("devman-requirements.txt");
        std::fs::write(&req, REQUIREMENTS)?;
        on_line("Bumble と依存パッケージを導入中（ハッシュを検証します）…");
        let code = runner.run_streaming(
            &self.python(),
            &[
                "-m".into(),
                "pip".into(),
                "install".into(),
                "--require-hashes".into(),
                "--no-input".into(),
                "--disable-pip-version-check".into(),
                "-r".into(),
                req.display().to_string(),
            ],
            on_line,
        )?;
        check(code, "pip install")
    }

    /// Bluetooth HCI dongles libusb can open (`bumble-usb-probe --hci-only`).
    pub fn dongles(&self, runner: &dyn CommandRunner) -> io::Result<Vec<Dongle>> {
        let out = runner.run(&self.tool("bumble-usb-probe"), &["--hci-only".into()])?;
        if !out.success() {
            // A Python traceback: its last line names the libusb error.
            let last = out
                .stderr
                .lines()
                .chain(out.stdout.lines())
                .map(str::trim)
                .rfind(|l| !l.is_empty())
                .unwrap_or("")
                .to_string();
            return Err(io::Error::other(format!(
                "USB デバイスを列挙できませんでした（{}）。ドングルのドライバーが WinUSB になっているか確認してください",
                if last.is_empty() { format!("終了コード {}", out.status) } else { last }
            )));
        }
        Ok(parse_usb_probe(&out.stdout))
    }
}

/// A USB Bluetooth controller as reported by `bumble-usb-probe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dongle {
    /// `usb:<index>` transport index.
    pub index: u32,
    /// `0A12:0001`
    pub id: String,
    pub name: String,
}

impl Dongle {
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            format!("usb:{}（{}）", self.index, self.id)
        } else {
            format!("usb:{}  {}（{}）", self.index, self.name, self.id)
        }
    }
}

pub fn parse_usb_probe(out: &str) -> Vec<Dongle> {
    let text = crate::bridge::strip_ansi(out);
    let mut v: Vec<Dongle> = Vec::new();
    let mut cur: Option<Dongle> = None;
    let mut manufacturer = String::new();
    let flush = |cur: &mut Option<Dongle>, m: &mut String, v: &mut Vec<Dongle>| {
        if let Some(mut d) = cur.take() {
            if d.name.is_empty() {
                d.name = m.clone();
            } else if !m.is_empty() {
                d.name = format!("{m} {}", d.name);
            }
            if d.index != u32::MAX {
                v.push(d);
            }
        }
        m.clear();
    };
    for line in text.lines() {
        let t = line.trim();
        if let Some(id) = t.strip_prefix("ID ") {
            flush(&mut cur, &mut manufacturer, &mut v);
            cur = Some(Dongle {
                index: u32::MAX,
                id: id.trim().to_string(),
                name: String::new(),
            });
        } else if let (Some(d), Some(names)) =
            (cur.as_mut(), t.strip_prefix("Bumble Transport Names:"))
        {
            if let Some(i) = names
                .split(" or ")
                .filter_map(|n| n.trim().strip_prefix("usb:"))
                .find_map(|n| n.parse::<u32>().ok())
            {
                d.index = i;
            }
        } else if let (Some(d), Some(p)) = (cur.as_mut(), t.strip_prefix("Product:")) {
            d.name = p.trim().to_string();
        } else if let Some(m) = t.strip_prefix("Manufacturer:") {
            manufacturer = m.trim().to_string();
        }
    }
    flush(&mut cur, &mut manufacturer, &mut v);
    v
}

/// `bumble-hci-bridge` arguments: netsim controller on 127.0.0.1 only, to `usb:<index>`.
pub fn bridge_args(port: u16, usb_index: u32) -> Vec<String> {
    vec![
        format!("android-netsim:127.0.0.1:{port},mode=controller"),
        format!("usb:{usb_index}"),
    ]
}

/// A free TCP port on 127.0.0.1.
pub fn free_port() -> io::Result<u16> {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(l.local_addr()?.port())
}

/// What a lock file records about the bridge it guards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockRecord {
    pub process: ProcessId,
    pub port: u16,
    pub avd: String,
}

impl LockRecord {
    fn to_json(&self) -> String {
        serde_json::json!({
            "pid": self.process.pid,
            "start": self.process.start,
            "exe": self.process.exe,
            "port": self.port,
            "avd": self.avd,
        })
        .to_string()
    }

    fn from_json(text: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        Some(Self {
            process: ProcessId {
                pid: u32::try_from(v.get("pid")?.as_u64()?).ok()?,
                start: v.get("start")?.as_u64()?,
                exe: v.get("exe")?.as_str()?.to_string(),
            },
            port: u16::try_from(v.get("port")?.as_u64()?).ok()?,
            avd: v.get("avd")?.as_str()?.to_string(),
        })
    }
}

/// Exclusive hold on one dongle: an OS file lock on `btbridge-<index>.lock`
/// kept for as long as the bridge runs. The file itself is never deleted.
#[derive(Debug)]
pub struct DongleLock {
    file: File,
    pub usb_index: u32,
}

fn lock_path(data_dir: &Path, usb_index: u32) -> PathBuf {
    data_dir.join(format!("btbridge-{usb_index}.lock"))
}

impl DongleLock {
    /// Take the lock. Fails when another devman holds it. A bridge left
    /// behind by a devman that ended abnormally is stopped first, but only
    /// if its process id, start time and executable all still match.
    pub fn acquire(data_dir: &Path, usb_index: u32) -> io::Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path(data_dir, usb_index))?;
        // A child process being started by another thread briefly shares
        // the descriptor (between fork and exec), keeping a just-released
        // lock busy; retry for a moment before reporting it as in use.
        let mut tries = 0;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if tries < 20 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        format!("ドングル usb:{usb_index} は別の devman が使用中です"),
                    ))
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        if let Some(rec) = LockRecord::from_json(&text) {
            let _ = process::stop(&rec.process);
        }
        let mut lock = Self { file, usb_index };
        lock.write(None)?;
        Ok(lock)
    }

    fn write(&mut self, rec: Option<&LockRecord>) -> io::Result<()> {
        self.file.set_len(0)?;
        self.file.rewind()?;
        if let Some(r) = rec {
            self.file.write_all(r.to_json().as_bytes())?;
        }
        self.file.flush()
    }
}

/// Stop bridges left behind by a devman that ended abnormally, for every
/// dongle lock not held by a running devman.
pub fn cleanup_stale(data_dir: &Path) {
    let Ok(rd) = std::fs::read_dir(data_dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(idx) = name
            .strip_prefix("btbridge-")
            .and_then(|r| r.strip_suffix(".lock"))
            .and_then(|i| i.parse::<u32>().ok())
        else {
            continue;
        };
        // Acquiring stops a matching leftover; dropping releases the lock.
        let _ = DongleLock::acquire(data_dir, idx);
    }
}

/// A running bridge.
#[derive(Debug)]
pub struct BridgeSession {
    pub avd: String,
    pub port: u16,
    pub process: Option<ProcessId>,
    lock: DongleLock,
}

impl BridgeSession {
    /// Stop the bridge process and release the dongle.
    pub fn stop(mut self) {
        if let Some(p) = &self.process {
            let _ = process::stop(p);
        }
        let _ = self.lock.write(None);
    }
}

/// Bridges started by this devman, one per AVD and one per dongle.
#[derive(Debug, Default)]
pub struct BridgeManager {
    /// Where the dongle lock files are.
    data_dir: PathBuf,
    sessions: HashMap<String, BridgeSession>,
}

impl BridgeManager {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            sessions: HashMap::new(),
        }
    }

    pub fn running(&self, avd: &str) -> Option<&BridgeSession> {
        self.sessions.get(avd)
    }

    pub fn avds(&self) -> Vec<String> {
        self.sessions.keys().cloned().collect()
    }

    /// Start a bridge for `avd` on dongle `usb_index`; returns the port to
    /// pass to the emulator. Waits until the bridge accepts connections.
    pub fn start(
        &mut self,
        runner: &dyn CommandRunner,
        env: &BumbleEnv,
        log: &Path,
        avd: &str,
        usb_index: u32,
        timeout: Duration,
    ) -> io::Result<u16> {
        if self.sessions.contains_key(avd) {
            return Err(err(format!(
                "{avd} の Bluetooth ブリッジはすでに動作中です"
            )));
        }
        if let Some(s) = self
            .sessions
            .values()
            .find(|s| s.lock.usb_index == usb_index)
        {
            return Err(err(format!(
                "ドングル usb:{usb_index} は {} が使用中です（1 つのドングルは 1 台の AVD にだけ割り当てられます）",
                s.avd
            )));
        }
        if !env.installed() {
            return Err(err(
                "Bumble が導入されていません（Bluetooth ブリッジの設定から導入してください）",
            ));
        }
        let mut lock = DongleLock::acquire(&self.data_dir, usb_index)?;
        let port = free_port()?;
        let pid = runner.spawn_detached_pid(
            &env.tool("bumble-hci-bridge"),
            &bridge_args(port, usb_index),
            Some(log),
        )?;
        let ident = process::identify(pid);
        if let Some(p) = &ident {
            lock.write(Some(&LockRecord {
                process: p.clone(),
                port,
                avd: avd.to_string(),
            }))?;
        }
        let session = BridgeSession {
            avd: avd.to_string(),
            port,
            process: ident,
            lock,
        };
        // Only this bridge's own port counts as ready; stop on early exit.
        let deadline = Instant::now() + timeout;
        loop {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            if TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok() {
                break;
            }
            let exited = session
                .process
                .as_ref()
                .is_some_and(|p| !process::is_same(p));
            if exited || Instant::now() >= deadline {
                let tail = std::fs::read_to_string(log)
                    .map(|t| t.lines().rev().take(3).collect::<Vec<_>>().join(" / "))
                    .unwrap_or_default();
                session.stop();
                return Err(err(if exited {
                    format!("Bluetooth ブリッジが終了しました: {tail}")
                } else {
                    format!("Bluetooth ブリッジが応答しません: {tail}")
                }));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        self.sessions.insert(avd.to_string(), session);
        Ok(port)
    }

    /// Stop the bridge of `avd`, if any.
    pub fn stop(&mut self, avd: &str) -> bool {
        match self.sessions.remove(avd) {
            Some(s) => {
                s.stop();
                true
            }
            None => false,
        }
    }

    /// Stop bridges whose AVD is no longer running.
    pub fn stop_except(&mut self, running: &[String]) -> Vec<String> {
        let gone: Vec<String> = self
            .sessions
            .keys()
            .filter(|a| !running.contains(a))
            .cloned()
            .collect();
        for a in &gone {
            self.stop(a);
        }
        gone
    }

    pub fn stop_all(&mut self) {
        for a in self.avds() {
            self.stop(&a);
        }
    }
}

/// Driver steps shown to the user (devman never changes drivers).
pub const DRIVER_HELP: &str = "1. Windows の内蔵 Bluetooth とは別に、専用の USB Bluetooth ドングル（Bluetooth 4.0 以上、Classic と LE の両対応）を用意します。\n\
2. Zadig（https://zadig.akeo.ie/）を起動し、Options → List All Devices でドングルを選び、ドライバに WinUSB を選んで Replace Driver を押します。内蔵アダプタを選ばないよう、USB ID を確認してください。\n\
3. 「ドングルを検出」でドングルが一覧に出ることを確認し、AVD に割り当てます。\n\
元に戻す: デバイスマネージャーでドングルを右クリック → デバイスのアンインストール（「ドライバーを削除」にチェック）→ 抜き差しすると元のドライバに戻ります。\n\
注意: ゲストで Bluetooth をオンにしたまま起動すると不安定なことがあります。ゲストの Bluetooth をオフにして起動し、起動後にオンにしてください。";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Output;
    use std::sync::Mutex;

    #[test]
    fn versions() {
        assert!(version_at_least("33.1.4.0", &MIN_EMULATOR));
        assert!(version_at_least("36.2.12", &MIN_EMULATOR));
        assert!(!version_at_least("33.1.3", &MIN_EMULATOR));
        assert!(!version_at_least("32.9", &MIN_EMULATOR));
        assert!(python_version_ok("Python 3.12.1\n"));
        assert!(python_version_ok("Python 3.13.0"));
        assert!(!python_version_ok("Python 3.11.9"));
        assert!(!python_version_ok("Python 3.10.9"));
        assert!(!python_version_ok("Python 2.7.18"));
        assert!(!python_version_ok(""));
    }

    #[test]
    fn requirements_are_hash_pinned() {
        let reqs: Vec<&str> = REQUIREMENTS
            .lines()
            .filter(|l| {
                !l.starts_with('#') && !l.trim_start().starts_with("--hash") && !l.trim().is_empty()
            })
            .collect();
        assert!(reqs
            .iter()
            .any(|l| l.starts_with(&format!("bumble=={BUMBLE_VERSION}"))));
        for r in &reqs {
            assert!(r.contains("=="), "pinned: {r}");
        }
        // Every requirement is followed by at least one sha256 hash.
        assert!(REQUIREMENTS.matches("--hash=sha256:").count() >= reqs.len());
    }

    #[test]
    fn parses_probe_output() {
        let out = "\u{1b}[30;43mID 0A12:0001\u{1b}[0m\n  Bumble Transport Names: usb:0 or usb:0A12:0001\n  Bus/Device:             001/004\n  Class:                  Wireless Controller\n  Subclass/Protocol:      1/1 [Bluetooth]\n  Manufacturer:           Cambridge Silicon Radio\n  Product:                CSR8510 A10\n\nID 8087:0029\n  Bumble Transport Names: usb:1 or usb:8087:0029\n  Bus/Device:             001/002\n\nID 1234:5678\n  Bumble Transport Names: usb:1234:5678\n";
        let d = parse_usb_probe(out);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].index, 0);
        assert_eq!(d[0].id, "0A12:0001");
        assert_eq!(d[0].name, "Cambridge Silicon Radio CSR8510 A10");
        assert_eq!(d[1].index, 1);
        assert!(d[0].label().starts_with("usb:0"));
    }

    #[test]
    fn bridge_binds_loopback_only() {
        let a = bridge_args(6402, 1);
        assert_eq!(
            a,
            ["android-netsim:127.0.0.1:6402,mode=controller", "usb:1"]
        );
        assert!(free_port().unwrap() > 0);
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("devman-bt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn lock_is_exclusive_and_stale_records_are_safe() {
        let d = tmp("lock");
        let a = DongleLock::acquire(&d, 0).unwrap();
        // Held: a second holder (another devman) is refused.
        let e = DongleLock::acquire(&d, 0).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
        // Another dongle is independent.
        let b = DongleLock::acquire(&d, 1).unwrap();
        drop((a, b));
        // A stale record whose PID now belongs to another process (this test)
        // must not stop that process.
        let me = process::identify(std::process::id()).unwrap();
        let stale = LockRecord {
            process: ProcessId {
                start: me.start.wrapping_add(1),
                ..me
            },
            port: 1,
            avd: "x".into(),
        };
        std::fs::write(lock_path(&d, 0), stale.to_json()).unwrap();
        cleanup_stale(&d);
        // Still alive (we are), and the record is cleared, the file kept.
        assert_eq!(std::fs::read_to_string(lock_path(&d, 0)).unwrap(), "");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Runner whose spawned "bridge" is a real listener on the requested port.
    #[derive(Default)]
    struct FakeBridge {
        listeners: Mutex<Vec<TcpListener>>,
        spawned: Mutex<Vec<String>>,
        fail: bool,
    }

    impl CommandRunner for FakeBridge {
        fn run_with_input(&self, _: &Path, _: &[String], _: &str) -> io::Result<Output> {
            Ok(Output::default())
        }
        fn run_streaming(
            &self,
            _: &Path,
            _: &[String],
            _: &mut dyn FnMut(&str),
        ) -> io::Result<i32> {
            Ok(0)
        }
        fn spawn_detached(&self, _: &Path, args: &[String], _: Option<&Path>) -> io::Result<()> {
            self.spawned.lock().unwrap().push(args.join(" "));
            if !self.fail {
                let port: u16 = args[0]
                    .split(':')
                    .nth(2)
                    .and_then(|p| p.split(',').next())
                    .unwrap()
                    .parse()
                    .unwrap();
                self.listeners
                    .lock()
                    .unwrap()
                    .push(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap());
            }
            Ok(())
        }
    }

    fn fake_env(d: &Path) -> BumbleEnv {
        let env = BumbleEnv::new(d);
        for t in ["bumble-hci-bridge", "bumble-usb-probe"] {
            std::fs::create_dir_all(env.tool(t).parent().unwrap()).unwrap();
            std::fs::write(env.tool(t), "").unwrap();
        }
        env
    }

    /// Tests that wait for a port: a bridge listening in one test must not
    /// make another test's port look ready.
    static PORTS: Mutex<()> = Mutex::new(());

    #[test]
    fn manager_assigns_each_dongle_once() {
        let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmp("mgr");
        let env = fake_env(&d);
        let r = FakeBridge::default();
        let mut m = BridgeManager::new(&d);
        let log = d.join("bt.log");
        let t = Duration::from_secs(2);
        let port = m.start(&r, &env, &log, "A", 0, t).unwrap();
        assert!(r.spawned.lock().unwrap()[0].contains(&format!("127.0.0.1:{port}")));
        // Same dongle for another AVD, or a second bridge for the same AVD: refused.
        assert!(m.start(&r, &env, &log, "B", 0, t).is_err());
        assert!(m.start(&r, &env, &log, "A", 1, t).is_err());
        // Another dongle works.
        m.start(&r, &env, &log, "B", 1, t).unwrap();
        // A stops: its bridge stops and the dongle is free again.
        assert_eq!(m.stop_except(&["B".to_string()]), ["A"]);
        assert!(m.running("A").is_none());
        m.start(&r, &env, &log, "C", 0, t).unwrap();
        m.stop_all();
        assert!(m.avds().is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn bridge_that_never_listens_releases_the_dongle() {
        let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmp("fail");
        let env = fake_env(&d);
        let r = FakeBridge {
            fail: true,
            ..FakeBridge::default()
        };
        let mut m = BridgeManager::new(&d);
        let log = d.join("bt.log");
        std::fs::write(&log, "ERROR: cannot open usb:0\n").unwrap();
        let e = m
            .start(&r, &env, &log, "A", 0, Duration::from_millis(300))
            .unwrap_err();
        assert!(e.to_string().contains("cannot open usb:0"));
        assert!(m.running("A").is_none());
        // The lock was released.
        drop(DongleLock::acquire(&d, 0).unwrap());
        // Not installed: refused before anything starts.
        let empty = tmp("noenv");
        assert!(m
            .start(&r, &BumbleEnv::new(&empty), &log, "A", 0, Duration::ZERO)
            .is_err());
        std::fs::remove_dir_all(d).unwrap();
        std::fs::remove_dir_all(empty).unwrap();
    }

    struct FakeProbe(Output);

    impl CommandRunner for FakeProbe {
        fn run_with_input(&self, _: &Path, _: &[String], _: &str) -> io::Result<Output> {
            Ok(self.0.clone())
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

    #[test]
    fn usb_probe_failure_is_an_error() {
        let env = BumbleEnv::new(Path::new("/nonexistent-data"));
        let failed = FakeProbe(Output {
            status: 1,
            stdout: String::new(),
            stderr: "Traceback (most recent call last):\n  File \"x\", line 1\nusb1.USBErrorOther: LIBUSB_ERROR_OTHER [-99]\n".into(),
        });
        let e = env.dongles(&failed).unwrap_err().to_string();
        assert!(e.contains("LIBUSB_ERROR_OTHER"), "{e}");
        let none = FakeProbe(Output::default());
        assert!(env.dongles(&none).unwrap().is_empty());
    }

    #[test]
    fn parses_real_usb_probe_output() {
        // bumble-usb-probe 0.0.236 on Windows, colours included.
        let out = "\x1b[30;43mID 8087:0032\x1b[0m\n\x1b[34m  Bumble Transport Names:\x1b[0m \x1b[36musb:0\x1b[0m or \x1b[36musb:8087:0032\x1b[0m\n\x1b[32m  Bus/Device:            \x1b[0m 001/008\n\x1b[32m  Class:                 \x1b[0m Wireless Controller\n\x1b[32m  Subclass/Protocol:     \x1b[0m 1/1 [Bluetooth]\n\n";
        let d = parse_usb_probe(out);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].index, 0);
        assert_eq!(d[0].id, "8087:0032");
        assert_eq!(d[0].label(), "usb:0（8087:0032）");
    }
}

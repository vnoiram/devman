//! User settings (`<data dir>/settings.json`) and the disk budget for the
//! SDK and AVD folders together.

use std::io;
use std::path::Path;

const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Write the tool log (`devman.log`). Off unless the user turns it on.
    pub log_enabled: bool,
    /// Upper bound for the SDK and AVD folders together in GiB; 0 = unlimited.
    pub disk_limit_gib: u64,
    /// `qemu-system-*` folder chosen by the user (empty = search).
    pub qemu_path: String,
    /// `scrcpy` executable chosen by the user (empty = search).
    pub scrcpy_path: String,
    /// WSL distribution for the container backend (empty = default).
    pub container_distro: String,
    /// Backend chosen last in the Create Device wizard (`avd`, `qemu`, `container`).
    pub last_backend: String,
    /// USB index of the Bluetooth dongle offered by default.
    pub bt_usb_index: Option<u32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            log_enabled: false,
            disk_limit_gib: 60,
            qemu_path: String::new(),
            scrcpy_path: String::new(),
            container_distro: String::new(),
            last_backend: String::new(),
            bt_usb_index: None,
        }
    }
}

impl Settings {
    pub const FILE_NAME: &'static str = "settings.json";

    /// Disk limit in bytes, `None` when unlimited.
    pub fn disk_limit_bytes(&self) -> Option<u64> {
        (self.disk_limit_gib > 0).then(|| self.disk_limit_gib.saturating_mul(GIB))
    }

    /// Parse; missing (older files), unknown or malformed fields fall back to
    /// their defaults.
    pub fn from_json(text: &str) -> Self {
        let d = Self::default();
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
            return d;
        };
        let text = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .filter(|s| !s.contains(['\n', '\r', '\0']))
                .map(str::to_string)
                .unwrap_or_default()
        };
        Self {
            log_enabled: v
                .get("log_enabled")
                .and_then(|x| x.as_bool())
                .unwrap_or(d.log_enabled),
            disk_limit_gib: v
                .get("disk_limit_gib")
                .and_then(|x| x.as_u64())
                .unwrap_or(d.disk_limit_gib),
            qemu_path: text("qemu_path"),
            scrcpy_path: text("scrcpy_path"),
            container_distro: text("container_distro"),
            last_backend: text("last_backend"),
            bt_usb_index: v
                .get("bt_usb_index")
                .and_then(|x| x.as_u64())
                .and_then(|n| u32::try_from(n).ok()),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&serde_json::json!({
            "log_enabled": self.log_enabled,
            "disk_limit_gib": self.disk_limit_gib,
            "qemu_path": self.qemu_path,
            "scrcpy_path": self.scrcpy_path,
            "container_distro": self.container_distro,
            "last_backend": self.last_backend,
            "bt_usb_index": self.bt_usb_index,
        }))
        .unwrap_or_default()
    }

    /// Defaults when the file is missing or unreadable.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .map(|t| Self::from_json(&t))
            .unwrap_or_default()
    }

    /// Write via a temporary file so a crash cannot leave a half-written file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("設定ファイルの場所が不正です"))?;
        std::fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        io::Write::write_all(&mut tmp, self.to_json().as_bytes())?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }
}

/// Total size of regular files under `dir`, without following symlinks.
/// A missing directory counts as 0.
pub fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(m) = std::fs::symlink_metadata(e.path()) else {
                continue;
            };
            if m.is_dir() {
                stack.push(e.path());
            } else if m.is_file() {
                total += m.len();
            }
        }
    }
    total
}

/// Human-readable GiB with one decimal.
pub fn gib(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / GIB as f64)
}

/// Size of each folder (missing ones count as 0). A folder inside another
/// listed one, or listed twice, is left out so nothing is counted twice.
pub fn folder_sizes(dirs: &[&Path]) -> Vec<(std::path::PathBuf, u64)> {
    let canon: Vec<std::path::PathBuf> = dirs
        .iter()
        .map(|d| d.canonicalize().unwrap_or_else(|_| d.to_path_buf()))
        .collect();
    canon
        .iter()
        .enumerate()
        .filter(|(i, d)| {
            !canon
                .iter()
                .enumerate()
                .any(|(j, o)| j != *i && d.starts_with(o) && (d.as_path() != o.as_path() || j < *i))
        })
        .map(|(i, d)| (dirs[i].to_path_buf(), dir_size(d)))
        .collect()
}

/// Combined size of several folders, see `folder_sizes`.
pub fn total_size(dirs: &[&Path]) -> u64 {
    folder_sizes(dirs).iter().map(|(_, n)| n).sum()
}

/// `sdk 1.2 GB、avd 5.3 GB` (folder names with their sizes).
pub fn sizes_text(sizes: &[(std::path::PathBuf, u64)]) -> String {
    sizes
        .iter()
        .map(|(p, n)| {
            let name = p
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string());
            format!("{name} {}", gib(*n))
        })
        .collect::<Vec<_>>()
        .join("、")
}

/// `6G`, `512M`, `800MB`, `1024K` → bytes. A bare number is taken in `bare_unit` bytes.
pub fn parse_size(text: &str, bare_unit: u64) -> Option<u64> {
    let t = text.trim();
    let digits = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let n: u64 = t[..digits].parse().ok()?;
    let unit = match t[digits..].trim().to_ascii_uppercase().as_str() {
        "" => bare_unit,
        "K" | "KB" => 1024,
        "M" | "MB" => 1024 * 1024,
        "G" | "GB" => GIB,
        "T" | "TB" => GIB * 1024,
        _ => return None,
    };
    n.checked_mul(unit)
}

/// Room a new AVD takes when it is created: the SD card image (written at
/// full size) plus a little for its configuration. The data partition and
/// snapshots only grow while the emulator runs, so they are not counted here.
pub fn avd_creation_bytes(config: &std::collections::BTreeMap<String, String>) -> u64 {
    const OVERHEAD: u64 = 16 * 1024 * 1024;
    let sdcard = config
        .get("sdcard.size")
        .and_then(|v| parse_size(v, 1024 * 1024))
        .unwrap_or(0);
    sdcard.saturating_add(OVERHEAD)
}

/// Space check for one operation that adds to the SDK / AVD folders.
#[derive(Debug, Clone)]
pub struct SizeBudget {
    /// Size of the counted folders when the operation started.
    pub base: u64,
    /// The same, per folder (for messages).
    pub parts: String,
    pub limit: u64,
    /// Room kept for what comes after this operation (the AVD to be created
    /// from a system image being downloaded).
    pub reserved: u64,
    download_total: u64,
    unzip_total: u64,
}

impl SizeBudget {
    /// Measure the folders now.
    pub fn measure(dirs: &[&Path], limit: u64) -> Self {
        let sizes = folder_sizes(dirs);
        Self {
            base: sizes.iter().map(|(_, n)| n).sum(),
            parts: sizes_text(&sizes),
            limit,
            reserved: 0,
            download_total: 0,
            unzip_total: 0,
        }
    }

    /// `None` when unlimited. Fails at once if the folders are already at the limit.
    pub fn start(dirs: &[&Path], limit: Option<u64>) -> io::Result<Option<Self>> {
        Self::start_reserving(dirs, limit, 0)
    }

    /// Like `start`, keeping `reserved` bytes free for a later step: every
    /// check counts them as already used.
    pub fn start_reserving(
        dirs: &[&Path],
        limit: Option<u64>,
        reserved: u64,
    ) -> io::Result<Option<Self>> {
        let Some(limit) = limit else { return Ok(None) };
        let b = Self {
            reserved,
            ..Self::measure(dirs, limit)
        };
        if b.base.saturating_add(reserved) >= limit {
            return Err(b.exceeded(reserved));
        }
        Ok(Some(b))
    }

    pub fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.base)
    }

    pub fn exceeded(&self, needed: u64) -> io::Error {
        let now = format!("現在 {}（{}）", gib(self.base), self.parts);
        let detail = if self.reserved > 0 && needed > self.reserved {
            format!(
                "（{now}、追加で {}: ダウンロード {} + 作成する AVD {}）",
                gib(needed),
                gib(needed - self.reserved),
                gib(self.reserved)
            )
        } else {
            format!("（{now}、追加で {}）", gib(needed))
        };
        io::Error::other(format!(
            "SDK と AVD の合計容量の上限（{}）を超えるため中止しました{detail}。設定で上限を変更するか、不要な AVD やスナップショットを削除してください。",
            gib(self.limit),
        ))
    }

    /// Fail if `extra` more bytes would not fit.
    pub fn check(&self, extra: u64) -> io::Result<()> {
        if self.base.saturating_add(extra) > self.limit {
            Err(self.exceeded(extra))
        } else {
            Ok(())
        }
    }

    /// Feed one sdkmanager progress line; returns `false` once the announced
    /// size no longer fits (the install should be stopped).
    pub fn observe(&mut self, line: &str) -> bool {
        if let Some(total) = progress_total(line) {
            if line.trim_start().starts_with("Unzipping") {
                self.unzip_total = self.unzip_total.max(total);
            } else {
                self.download_total = self.download_total.max(total);
            }
        }
        self.check(self.needed()).is_ok()
    }

    /// What this operation leaves behind, the reserved room included. The
    /// downloaded archive is removed after unpacking, so only the larger of
    /// archive and unpacked size counts.
    pub fn needed(&self) -> u64 {
        self.download_total
            .max(self.unzip_total)
            .saturating_add(self.reserved)
    }
}

/// Total size in a sdkmanager progress line: `... ( 804.0 MB/ 1.9 GB) ...` → bytes of `1.9 GB`.
pub fn progress_total(line: &str) -> Option<u64> {
    let open = line.rfind('(')?;
    let close = line[open..].find(')')? + open;
    let inner = &line[open + 1..close];
    let total = inner.split('/').nth(1)?.trim();
    let (num, unit) = total.split_once(char::is_whitespace)?;
    let n: f64 = num.trim().parse().ok()?;
    let mul = match unit.trim() {
        "B" => 1.0,
        "kB" | "KB" | "KiB" => 1024.0,
        "MB" | "MiB" => 1024.0 * 1024.0,
        "GB" | "GiB" => GIB as f64,
        _ => return None,
    };
    Some((n * mul) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_defaults() {
        let d = Settings::default();
        assert!(!d.log_enabled);
        assert_eq!(d.disk_limit_gib, 60);
        assert_eq!(d.disk_limit_bytes(), Some(60 * GIB));
        let s = Settings {
            log_enabled: true,
            disk_limit_gib: 0,
            ..Settings::default()
        };
        assert_eq!(Settings::from_json(&s.to_json()), s);
        assert_eq!(s.disk_limit_bytes(), None);
        assert_eq!(Settings::from_json("not json"), d);
        assert_eq!(
            Settings::from_json(r#"{"log_enabled":"yes","disk_limit_gib":-1}"#),
            d
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join(Settings::FILE_NAME);
        assert_eq!(Settings::load(&path), d);
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
    }

    #[test]
    fn old_settings_keep_values_through_new_fields() {
        // A file written before the backend settings existed.
        let old = r#"{"log_enabled":true,"disk_limit_gib":0}"#;
        let mut s = Settings::from_json(old);
        assert!(s.log_enabled && s.disk_limit_gib == 0);
        assert_eq!(s.last_backend, "");
        s.last_backend = "container".into();
        s.scrcpy_path = "/opt/scrcpy/scrcpy".into();
        s.bt_usb_index = Some(1);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(Settings::FILE_NAME);
        s.save(&path).unwrap();
        let back = Settings::load(&path);
        assert!(back.log_enabled && back.disk_limit_gib == 0);
        assert_eq!(back, s);
        // Control characters are not taken from the file.
        assert_eq!(Settings::from_json(r#"{"qemu_path":"a\nb"}"#).qemu_path, "");
    }

    #[test]
    fn measures_directory_size() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        std::fs::write(dir.path().join("x"), [0u8; 10]).unwrap();
        std::fs::write(dir.path().join("a/b/y"), [0u8; 5]).unwrap();
        assert_eq!(dir_size(dir.path()), 15);
        assert_eq!(dir_size(&dir.path().join("missing")), 0);
    }

    #[test]
    fn parses_sizes_and_estimates_avds() {
        assert_eq!(parse_size("6G", 1), Some(6 * GIB));
        assert_eq!(parse_size(" 512M ", 1), Some(512 << 20));
        assert_eq!(parse_size("800MB", 1), Some(800 << 20));
        assert_eq!(parse_size("2048", 1 << 20), Some(2 * GIB));
        assert_eq!(parse_size("6442450944", 1), Some(6 * GIB));
        assert_eq!(parse_size("6X", 1), None);
        assert_eq!(parse_size("", 1), None);

        let cfg = |v: &[(&str, &str)]| {
            v.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let mb = 1u64 << 20;
        assert_eq!(
            avd_creation_bytes(&cfg(&[
                ("disk.dataPartition.size", "6G"),
                ("sdcard.size", "512M"),
                ("hw.ramSize", "2048"),
            ])),
            512 * mb + 16 * mb
        );
        // No SD card: only the configuration.
        assert_eq!(avd_creation_bytes(&cfg(&[])), 16 * mb);
    }

    #[test]
    fn nested_folders_are_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("avd");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(dir.path().join("a"), [0u8; 10]).unwrap();
        std::fs::write(inner.join("b"), [0u8; 5]).unwrap();
        assert_eq!(total_size(&[dir.path(), &inner]), 15);
        assert_eq!(total_size(&[&inner, dir.path()]), 15);
        assert_eq!(total_size(&[dir.path(), dir.path()]), 15);
        assert_eq!(total_size(&[&inner]), 5);
        let sizes = folder_sizes(&[dir.path(), &inner]);
        assert_eq!(sizes.len(), 1);
        assert!(sizes_text(&folder_sizes(&[&inner])).starts_with("avd 0.0 GB"));
    }

    #[test]
    fn parses_progress_totals() {
        assert_eq!(
            progress_total("x.zip [###.]  99% ( 804.0 MB/ 805.1 MB) ETA: 1s"),
            Some((805.1 * 1048576.0) as u64)
        );
        assert_eq!(
            progress_total("Unzipping y... [#]   1% (  23.1 MB/   1.9 GB) ETA: -----"),
            Some((1.9 * GIB as f64) as u64)
        );
        assert_eq!(progress_total("Warning: (something)"), None);
    }

    #[test]
    fn budget_stops_oversized_installs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), [0u8; 100]).unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("g"), [0u8; 50]).unwrap();
        let dirs = [dir.path(), other.path()];
        assert!(SizeBudget::start(&dirs, None).unwrap().is_none());
        assert!(SizeBudget::start(&dirs, Some(150)).is_err());
        assert!(SizeBudget::start(&dirs[..1], Some(150)).is_ok());

        let mut b = SizeBudget::start(&dirs, Some(3 * GIB)).unwrap().unwrap();
        assert_eq!(b.remaining(), 3 * GIB - 150);
        assert!(b.observe("a.zip [#]  1% ( 1.0 MB/ 1.0 GB) ETA: 9s"));
        // Archive and unpacked copy are not added up.
        assert!(b.observe("Unzipping a... [#]  1% ( 1.0 MB/ 2.5 GB) ETA: -----"));
        assert_eq!(b.needed(), (2.5 * GIB as f64) as u64);
        assert!(!b.observe("Unzipping a... [#]  2% ( 2.0 MB/ 3.1 GB) ETA: -----"));
        assert!(b.check(GIB).is_ok() && b.check(3 * GIB).is_err());

        // Room kept for the AVD counts during the download as well.
        assert!(SizeBudget::start_reserving(&dirs, Some(3 * GIB), 3 * GIB).is_err());
        let mut r = SizeBudget::start_reserving(&dirs, Some(3 * GIB), GIB)
            .unwrap()
            .unwrap();
        assert!(r.observe("a.zip [#]  1% ( 1.0 MB/ 1.0 GB) ETA: 9s"));
        assert!(!r.observe("Unzipping a... [#]  1% ( 1.0 MB/ 2.0 GB) ETA: -----"));
        let msg = r.exceeded(r.needed()).to_string();
        assert!(
            msg.contains("ダウンロード 2.0 GB + 作成する AVD 1.0 GB"),
            "{msg}"
        );
    }
}

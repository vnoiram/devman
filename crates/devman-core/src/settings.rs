//! User settings (`<data dir>/settings.json`) and the disk budget for the
//! SDK and AVD folders together.

use std::io;
use std::path::Path;

const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Write the tool log (`devman.log`). Off unless the user turns it on.
    pub log_enabled: bool,
    /// Upper bound for the SDK and AVD folders together in GiB; 0 = unlimited.
    pub disk_limit_gib: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            log_enabled: false,
            disk_limit_gib: 60,
        }
    }
}

impl Settings {
    pub const FILE_NAME: &'static str = "settings.json";

    /// Disk limit in bytes, `None` when unlimited.
    pub fn disk_limit_bytes(&self) -> Option<u64> {
        (self.disk_limit_gib > 0).then(|| self.disk_limit_gib.saturating_mul(GIB))
    }

    /// Parse; unknown or malformed fields fall back to their defaults.
    pub fn from_json(text: &str) -> Self {
        let d = Self::default();
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
            return d;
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
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::json!({
            "log_enabled": self.log_enabled,
            "disk_limit_gib": self.disk_limit_gib,
        })
        .to_string()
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

/// Combined size of several folders (missing ones count as 0).
pub fn total_size(dirs: &[&Path]) -> u64 {
    dirs.iter().map(|d| dir_size(d)).sum()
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

/// Most an AVD with this `config.ini` can grow to: the data partition, the
/// SD card and one RAM snapshot. Missing values use the emulator's defaults.
pub fn estimate_avd_bytes(config: &std::collections::BTreeMap<String, String>) -> u64 {
    let get = |k: &str, unit: u64, default: u64| {
        config
            .get(k)
            .and_then(|v| parse_size(v, unit))
            .unwrap_or(default)
    };
    let data = get("disk.dataPartition.size", 1, 6 * GIB);
    let sdcard = get("sdcard.size", 1024 * 1024, 0);
    let ram = get("hw.ramSize", 1024 * 1024, 2 * GIB);
    data.saturating_add(sdcard).saturating_add(ram)
}

/// Space check for one operation that adds to the SDK / AVD folders.
#[derive(Debug, Clone, Copy)]
pub struct SizeBudget {
    /// Size of the counted folders when the operation started.
    pub base: u64,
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
        Self {
            base: total_size(dirs),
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
        let detail = if self.reserved > 0 && needed > self.reserved {
            format!(
                "（現在 {}、追加で最大 {}: ダウンロード {} + 作成する AVD {}）",
                gib(self.base),
                gib(needed),
                gib(needed - self.reserved),
                gib(self.reserved)
            )
        } else {
            format!("（現在 {}、追加で最大 {}）", gib(self.base), gib(needed))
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
    /// download plus unpacked size no longer fits (the install should be stopped).
    /// The archive and its unpacked copy are counted together, since both exist
    /// at the end of unpacking.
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

    /// Everything this operation may add, the reserved room included.
    pub fn needed(&self) -> u64 {
        self.download_total
            .saturating_add(self.unzip_total)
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
        assert_eq!(
            estimate_avd_bytes(&cfg(&[
                ("disk.dataPartition.size", "6G"),
                ("sdcard.size", "512M"),
                ("hw.ramSize", "2048"),
            ])),
            6 * GIB + (512 << 20) + 2 * GIB
        );
        // Defaults when unset: 6 GB data, no SD card, 2 GB RAM.
        assert_eq!(estimate_avd_bytes(&cfg(&[])), 8 * GIB);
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
        assert!(b.observe("Unzipping a... [#]  1% ( 1.0 MB/ 1.5 GB) ETA: -----"));
        assert!(!b.observe("Unzipping a... [#]  2% ( 2.0 MB/ 2.1 GB) ETA: -----"));
        assert!(b.check(GIB).is_ok() && b.check(3 * GIB).is_err());

        // Room kept for the AVD counts during the download as well.
        assert!(SizeBudget::start_reserving(&dirs, Some(3 * GIB), 3 * GIB).is_err());
        let mut r = SizeBudget::start_reserving(&dirs, Some(3 * GIB), GIB)
            .unwrap()
            .unwrap();
        assert!(r.observe("a.zip [#]  1% ( 1.0 MB/ 1.0 GB) ETA: 9s"));
        assert!(!r.observe("Unzipping a... [#]  1% ( 1.0 MB/ 1.0 GB) ETA: -----"));
        let msg = r.exceeded(r.needed()).to_string();
        assert!(
            msg.contains("ダウンロード 2.0 GB + 作成する AVD 1.0 GB"),
            "{msg}"
        );
    }
}

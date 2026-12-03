//! User settings (`<data dir>/settings.json`) and the SDK folder size budget.

use std::io;
use std::path::Path;

const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Write the tool log (`devman.log`). Off unless the user turns it on.
    pub log_enabled: bool,
    /// Upper bound for the SDK folder in GiB; 0 = unlimited.
    pub sdk_limit_gib: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            log_enabled: false,
            sdk_limit_gib: 20,
        }
    }
}

impl Settings {
    pub const FILE_NAME: &'static str = "settings.json";

    /// SDK size limit in bytes, `None` when unlimited.
    pub fn sdk_limit_bytes(&self) -> Option<u64> {
        (self.sdk_limit_gib > 0).then(|| self.sdk_limit_gib.saturating_mul(GIB))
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
            sdk_limit_gib: v
                .get("sdk_limit_gib")
                .and_then(|x| x.as_u64())
                .unwrap_or(d.sdk_limit_gib),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::json!({
            "log_enabled": self.log_enabled,
            "sdk_limit_gib": self.sdk_limit_gib,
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

/// Space check for one install into the SDK folder.
#[derive(Debug, Clone, Copy)]
pub struct SizeBudget {
    /// SDK folder size when the install started.
    pub base: u64,
    pub limit: u64,
    download_total: u64,
    unzip_total: u64,
}

impl SizeBudget {
    /// `None` when unlimited. Fails at once if the folder is already at the limit.
    pub fn start(sdk_root: &Path, limit: Option<u64>) -> io::Result<Option<Self>> {
        let Some(limit) = limit else { return Ok(None) };
        let base = dir_size(sdk_root);
        let b = Self {
            base,
            limit,
            download_total: 0,
            unzip_total: 0,
        };
        if base >= limit {
            return Err(b.exceeded(0));
        }
        Ok(Some(b))
    }

    pub fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.base)
    }

    pub fn exceeded(&self, needed: u64) -> io::Error {
        io::Error::other(format!(
            "SDK フォルダの容量上限（{}）を超えるため中止しました（現在 {}、追加で約 {} 必要）。設定で上限を変更できます。",
            gib(self.limit),
            gib(self.base),
            gib(needed)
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

    pub fn needed(&self) -> u64 {
        self.download_total.saturating_add(self.unzip_total)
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
        assert_eq!(d.sdk_limit_gib, 20);
        assert_eq!(d.sdk_limit_bytes(), Some(20 * GIB));
        let s = Settings {
            log_enabled: true,
            sdk_limit_gib: 0,
        };
        assert_eq!(Settings::from_json(&s.to_json()), s);
        assert_eq!(s.sdk_limit_bytes(), None);
        assert_eq!(Settings::from_json("not json"), d);
        assert_eq!(
            Settings::from_json(r#"{"log_enabled":"yes","sdk_limit_gib":-1}"#),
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
        assert!(SizeBudget::start(dir.path(), None).unwrap().is_none());
        assert!(SizeBudget::start(dir.path(), Some(100)).is_err());

        let mut b = SizeBudget::start(dir.path(), Some(3 * GIB))
            .unwrap()
            .unwrap();
        assert_eq!(b.remaining(), 3 * GIB - 100);
        assert!(b.observe("a.zip [#]  1% ( 1.0 MB/ 1.0 GB) ETA: 9s"));
        assert!(b.observe("Unzipping a... [#]  1% ( 1.0 MB/ 1.5 GB) ETA: -----"));
        assert!(!b.observe("Unzipping a... [#]  2% ( 2.0 MB/ 2.1 GB) ETA: -----"));
        assert!(b.check(GIB).is_ok() && b.check(3 * GIB).is_err());
    }
}

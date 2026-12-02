//! Direct parsing and editing of `~/.android/avd` data (no JVM needed).

use crate::ini::parse_ini;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Avd {
    pub name: String,
    pub display_name: String,
    pub dir: PathBuf,
    pub api: Option<String>,
    pub abi: Option<String>,
    pub tag: Option<String>,
    pub device: Option<String>,
    pub resolution: Option<(u32, u32)>,
    pub ram_mb: Option<u32>,
    pub config: BTreeMap<String, String>,
}

/// Extract an API level / codename from `android-34`, or from a sysdir like
/// `system-images/android-34/google_apis/x86_64/`.
pub fn api_from_target(s: &str) -> Option<String> {
    s.split(['/', '\\'])
        .find_map(|p| p.strip_prefix("android-"))
        .map(|s| s.to_string())
}

impl Avd {
    pub fn from_parts(name: &str, dir: PathBuf, outer: &BTreeMap<String, String>, config: BTreeMap<String, String>) -> Self {
        let get = |k: &str| config.get(k).filter(|v| !v.is_empty()).cloned();
        let sysdir = get("image.sysdir.1");
        let api = sysdir
            .as_deref()
            .and_then(api_from_target)
            .or_else(|| outer.get("target").and_then(|t| api_from_target(t)));
        let abi = get("abi.type").or_else(|| {
            sysdir.as_deref().and_then(|s| {
                s.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().map(|x| x.to_string())
            })
        });
        let resolution = match (
            get("hw.lcd.width").and_then(|v| v.parse().ok()),
            get("hw.lcd.height").and_then(|v| v.parse().ok()),
        ) {
            (Some(w), Some(h)) => Some((w, h)),
            _ => None,
        };
        let display_name = get("avd.ini.displayname").unwrap_or_else(|| name.replace('_', " "));
        Avd {
            name: name.to_string(),
            display_name,
            dir,
            api,
            abi,
            tag: get("tag.id"),
            device: get("hw.device.name"),
            resolution,
            ram_mb: get("hw.ramSize").and_then(|v| v.trim_end_matches(['M', 'm']).parse().ok()),
            config,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AvdHome {
    pub root: PathBuf,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
}

impl AvdHome {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn ini_path(&self, name: &str) -> PathBuf {
        self.root.join(format!("{name}.ini"))
    }

    fn check(name: &str) -> io::Result<()> {
        if valid_name(name) {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidInput, format!("invalid AVD name: {name:?}")))
        }
    }

    /// List AVDs sorted by name. A missing home yields an empty list.
    pub fn list(&self) -> io::Result<Vec<Avd>> {
        let rd = match fs::read_dir(&self.root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("ini") {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|s| s.to_str()) else { continue };
            if let Ok(avd) = self.load(name) {
                out.push(avd);
            }
        }
        out.sort_by_key(|a| a.name.to_lowercase());
        Ok(out)
    }

    pub fn load(&self, name: &str) -> io::Result<Avd> {
        Self::check(name)?;
        let outer = parse_ini(&fs::read_to_string(self.ini_path(name))?);
        let dir = match outer.get("path") {
            Some(p) if Path::new(p).is_dir() => PathBuf::from(p),
            // Fall back (e.g. path was written on another machine).
            _ => match outer.get("path.rel") {
                Some(rel) => self.root.parent().map(|p| p.join(rel)).unwrap_or_else(|| self.root.join(format!("{name}.avd"))),
                None => self.root.join(format!("{name}.avd")),
            },
        };
        let cfg = fs::read_to_string(dir.join("config.ini")).map(|t| parse_ini(&t)).unwrap_or_default();
        Ok(Avd::from_parts(name, dir, &outer, cfg))
    }

    /// Remove an AVD (ini + data directory).
    pub fn delete(&self, name: &str) -> io::Result<()> {
        let avd = self.load(name)?;
        // Only remove a directory that really is an AVD (has config.ini).
        if avd.dir.join("config.ini").is_file() {
            fs::remove_dir_all(&avd.dir)?;
        }
        fs::remove_file(self.ini_path(name))
    }

    /// Duplicate an AVD under a new name. Runtime state (snapshots, locks,
    /// generated hardware-qemu.ini) is not copied.
    pub fn duplicate(&self, src: &str, dst: &str) -> io::Result<Avd> {
        Self::check(dst)?;
        if self.ini_path(dst).exists() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("AVD {dst} already exists")));
        }
        let avd = self.load(src)?;
        let new_dir = self.root.join(format!("{dst}.avd"));
        copy_dir_filtered(&avd.dir, &new_dir)?;
        let cfg_path = new_dir.join("config.ini");
        if cfg_path.is_file() {
            let mut updates = BTreeMap::new();
            updates.insert("AvdId".to_string(), dst.to_string());
            updates.insert("avd.ini.displayname".to_string(), dst.replace('_', " "));
            update_ini_file(&cfg_path, &updates)?;
        }
        let outer = format!(
            "avd.ini.encoding=UTF-8\npath={}\npath.rel=avd/{dst}.avd\ntarget={}\n",
            new_dir.display(),
            fs::read_to_string(self.ini_path(src))
                .ok()
                .and_then(|t| parse_ini(&t).get("target").cloned())
                .unwrap_or_default()
        );
        fs::write(self.ini_path(dst), outer)?;
        self.load(dst)
    }

    /// Update (or add) keys in an AVD's config.ini, preserving other lines.
    pub fn update_config(&self, name: &str, updates: &BTreeMap<String, String>) -> io::Result<()> {
        for (k, v) in updates {
            if k.is_empty() || k.contains(['=', '\n', '\r']) || v.contains(['\n', '\r']) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("invalid config entry: {k:?}")));
            }
        }
        let avd = self.load(name)?;
        update_ini_file(&avd.dir.join("config.ini"), updates)
    }

    pub fn snapshots(&self, name: &str) -> io::Result<Vec<String>> {
        let avd = self.load(name)?;
        let dir = avd.dir.join("snapshots");
        let mut v: Vec<String> = match fs::read_dir(&dir) {
            Ok(rd) => rd
                .flatten()
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        v.sort();
        Ok(v)
    }

    pub fn delete_snapshot(&self, name: &str, snapshot: &str) -> io::Result<()> {
        Self::check(snapshot)?;
        let avd = self.load(name)?;
        fs::remove_dir_all(avd.dir.join("snapshots").join(snapshot))
    }
}

fn copy_dir_filtered(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let n = name.to_string_lossy();
        if n == "snapshots" || n == "hardware-qemu.ini" || n.ends_with(".lock") || n == "multiinstance.lock" {
            continue;
        }
        let to = dst.join(&name);
        if entry.file_type()?.is_dir() {
            copy_dir_filtered(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Rewrite `text` with `updates` applied: existing keys replaced in place,
/// new keys appended.
pub fn apply_ini_updates(text: &str, updates: &BTreeMap<String, String>) -> String {
    let mut seen = std::collections::BTreeSet::new();
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| {
            let t = line.trim();
            if !t.starts_with('#') && !t.starts_with(';') {
                if let Some((k, _)) = t.split_once('=') {
                    let k = k.trim();
                    if let Some(v) = updates.get(k) {
                        seen.insert(k.to_string());
                        return format!("{k}={v}");
                    }
                }
            }
            line.to_string()
        })
        .collect();
    for (k, v) in updates {
        if !seen.contains(k) {
            lines.push(format!("{k}={v}"));
        }
    }
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

fn update_ini_file(path: &Path, updates: &BTreeMap<String, String>) -> io::Result<()> {
    let text = fs::read_to_string(path)?;
    fs::write(path, apply_ini_updates(&text, updates))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("devman-avd-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn make_avd(home: &Path, name: &str) {
        let dir = home.join(format!("{name}.avd"));
        fs::create_dir_all(dir.join("snapshots/snap1")).unwrap();
        fs::write(
            dir.join("config.ini"),
            "AvdId=Pixel_7\navd.ini.displayname=Pixel 7\nabi.type=x86_64\nhw.lcd.width=1080\nhw.lcd.height=2400\nhw.ramSize=2048\nhw.gpu.mode=auto\nimage.sysdir.1=system-images/android-34/google_apis/x86_64/\ntag.id=google_apis\nhw.device.name=pixel_7\n",
        )
        .unwrap();
        fs::write(dir.join("hardware-qemu.ini"), "x=1").unwrap();
        fs::write(
            home.join(format!("{name}.ini")),
            format!("avd.ini.encoding=UTF-8\npath={}\npath.rel=avd/{name}.avd\ntarget=android-34\n", dir.display()),
        )
        .unwrap();
    }

    #[test]
    fn lists_and_parses() {
        let h = tmp("list");
        make_avd(&h, "Pixel_7");
        let list = AvdHome::new(&h).list().unwrap();
        assert_eq!(list.len(), 1);
        let a = &list[0];
        assert_eq!(a.display_name, "Pixel 7");
        assert_eq!(a.api.as_deref(), Some("34"));
        assert_eq!(a.abi.as_deref(), Some("x86_64"));
        assert_eq!(a.resolution, Some((1080, 2400)));
        assert_eq!(a.ram_mb, Some(2048));
        fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn missing_home_is_empty() {
        assert!(AvdHome::new("/nonexistent/avd").list().unwrap().is_empty());
    }

    #[test]
    fn rejects_bad_names() {
        let h = AvdHome::new("/tmp");
        assert!(h.load("../x").is_err());
        assert!(h.delete_snapshot("a", "..").is_err());
        let mut u = BTreeMap::new();
        u.insert("hw.ramSize".to_string(), "1\nhw.evil=1".to_string());
        assert!(h.update_config("a", &u).is_err());
    }

    #[test]
    fn update_duplicate_delete_snapshots() {
        let h = tmp("ops");
        make_avd(&h, "Pixel_7");
        let home = AvdHome::new(&h);
        let mut u = BTreeMap::new();
        u.insert("hw.ramSize".into(), "4096".into());
        u.insert("hw.newkey".into(), "1".into());
        home.update_config("Pixel_7", &u).unwrap();
        let a = home.load("Pixel_7").unwrap();
        assert_eq!(a.ram_mb, Some(4096));
        assert_eq!(a.config["hw.newkey"], "1");
        assert_eq!(a.config["hw.gpu.mode"], "auto");

        assert_eq!(home.snapshots("Pixel_7").unwrap(), vec!["snap1"]);
        let d = home.duplicate("Pixel_7", "Copy_1").unwrap();
        assert_eq!(d.config["AvdId"], "Copy_1");
        assert!(home.snapshots("Copy_1").unwrap().is_empty());
        assert!(!d.dir.join("hardware-qemu.ini").exists());
        assert!(home.duplicate("Pixel_7", "Copy_1").is_err());

        home.delete_snapshot("Pixel_7", "snap1").unwrap();
        assert!(home.snapshots("Pixel_7").unwrap().is_empty());

        home.delete("Copy_1").unwrap();
        assert_eq!(home.list().unwrap().len(), 1);
        assert!(!h.join("Copy_1.avd").exists());
        fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn api_from_target_cases() {
        assert_eq!(api_from_target("android-34").as_deref(), Some("34"));
        assert_eq!(api_from_target("system-images/android-UpsideDownCake/google_apis/x86_64/").as_deref(), Some("UpsideDownCake"));
        assert_eq!(api_from_target("foo"), None);
    }
}

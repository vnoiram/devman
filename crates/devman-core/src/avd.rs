//! Direct parsing and editing of `~/.android/avd` data (no JVM needed).

use crate::ini::parse_ini;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FormFactor {
    #[default]
    Phone,
    Tablet,
    Wear,
    Desktop,
    Tv,
    Automotive,
    Xr,
}

impl FormFactor {
    /// Same categories, in the same order, as Android Studio's Device Manager.
    pub const ALL: [FormFactor; 7] = [
        Self::Phone,
        Self::Tablet,
        Self::Wear,
        Self::Desktop,
        Self::Tv,
        Self::Automotive,
        Self::Xr,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Phone => "Phone",
            Self::Tablet => "Tablet",
            Self::Wear => "Wear OS",
            Self::Desktop => "Desktop",
            Self::Tv => "TV",
            Self::Automotive => "Automotive",
            Self::Xr => "XR",
        }
    }

    /// Classify from a system-image tag id and/or device name/id.
    pub fn classify(tag: Option<&str>, device: &str) -> Self {
        let tag = tag.unwrap_or("").to_ascii_lowercase();
        let d = device.to_ascii_lowercase();
        if tag.contains("xr")
            || d.starts_with("xr")
            || d.contains("xr_")
            || d.contains(" xr")
            || d.contains("glasses")
            || d.contains("headset")
        {
            Self::Xr
        } else if tag.contains("wear") || d.contains("wear") {
            Self::Wear
        } else if tag.contains("tv")
            || d.contains("tv_")
            || d.starts_with("tv")
            || d.contains("android tv")
        {
            Self::Tv
        } else if tag.contains("automotive") || d.contains("automotive") {
            Self::Automotive
        } else if tag.contains("desktop") || d.contains("desktop") {
            Self::Desktop
        } else if d.contains("tablet")
            // Foldables are listed under Phone, as in Android Studio.
            || d.contains("freeform")
            || d.contains("nexus_7")
            || d.contains("nexus_9")
            || d.contains("nexus_10")
            || d.contains("nexus 7")
            || d.contains("nexus 9")
            || d.contains("nexus 10")
            || d.contains("pixel_c")
            || d.contains("pixel c")
        {
            Self::Tablet
        } else {
            Self::Phone
        }
    }
}

/// `34` → `Android 14`; unknown/codename values are returned as-is.
pub fn android_version(api: &str) -> Option<String> {
    if let Some(v) = android_version_exact(api) {
        return Some(v.to_string());
    }
    // Minor SDK releases (`37.2`): name the base release and keep the SDK number.
    let (major, minor) = api.split_once('.')?;
    if minor.is_empty() || !minor.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    android_version_exact(major)
        .and_then(|v| v.split(' ').next())
        .map(|v| format!("{v} minor release"))
}

fn android_version_exact(api: &str) -> Option<&'static str> {
    Some(match api {
        "21" => "5.0 Lollipop",
        "22" => "5.1 Lollipop",
        "23" => "6.0 Marshmallow",
        "24" => "7.0 Nougat",
        "25" => "7.1 Nougat",
        "26" => "8.0 Oreo",
        "27" => "8.1 Oreo",
        "28" => "9 Pie",
        "29" => "10 Q",
        "30" => "11 R",
        "31" => "12 S",
        "32" => "12L",
        "33" => "13 Tiramisu",
        "34" => "14 UpsideDownCake",
        "35" => "15 VanillaIceCream",
        "36" => "16 Baklava",
        "36.1" => "16 QPR2",
        "37" | "37.0" => "17 CinnamonBun",
        _ => return None,
    })
}

/// `API 34 (Android 14 UpsideDownCake)` style label.
pub fn api_label(api: &str) -> String {
    match android_version(api) {
        Some(v) => format!("API {api} (Android {v})"),
        None => format!("API {api}"),
    }
}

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
    pub density: Option<u32>,
    pub play_store: bool,
    pub form_factor: FormFactor,
    /// Total size of the AVD directory in bytes.
    pub disk_size: u64,
    pub config: BTreeMap<String, String>,
}

/// Sum of file sizes under `dir` (0 if unreadable).
pub fn dir_size(dir: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

/// Human readable size (`1.5 GB`).
pub fn format_size(bytes: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let (mut v, mut i) = (bytes as f64, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// Extract an API level / codename from `android-34`, or from a sysdir like
/// `system-images/android-34/google_apis/x86_64/`.
pub fn api_from_target(s: &str) -> Option<String> {
    s.split(['/', '\\'])
        .find_map(|p| p.strip_prefix("android-"))
        .map(|s| s.to_string())
}

impl Avd {
    /// `image.sysdir.1` (relative to the SDK root).
    pub fn sysdir(&self) -> Option<&str> {
        self.config
            .get("image.sysdir.1")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    /// ARM app support estimated from the image (no running device needed).
    pub fn arm_estimate(&self) -> crate::backend::ArmSupport {
        match (&self.abi, &self.api) {
            (Some(abi), Some(api)) => {
                crate::armcompat::arm_support_for(abi, self.tag.as_deref().unwrap_or(""), api)
            }
            _ => crate::backend::ArmSupport::Unknown,
        }
    }

    pub fn from_parts(
        name: &str,
        dir: PathBuf,
        outer: &BTreeMap<String, String>,
        config: BTreeMap<String, String>,
    ) -> Self {
        let get = |k: &str| config.get(k).filter(|v| !v.is_empty()).cloned();
        let sysdir = get("image.sysdir.1");
        let api = sysdir
            .as_deref()
            .and_then(api_from_target)
            .or_else(|| outer.get("target").and_then(|t| api_from_target(t)));
        let abi = get("abi.type").or_else(|| {
            sysdir.as_deref().and_then(|s| {
                s.trim_end_matches(['/', '\\'])
                    .rsplit(['/', '\\'])
                    .next()
                    .map(|x| x.to_string())
            })
        });
        let resolution = match (
            get("hw.lcd.width").and_then(|v| v.parse().ok()),
            get("hw.lcd.height").and_then(|v| v.parse().ok()),
        ) {
            (Some(w), Some(h)) => Some((w, h)),
            _ => None,
        };
        let device_name = get("hw.device.name").unwrap_or_default();
        let tag = get("tag.id");
        let play_store = get("PlayStore.enabled").is_some_and(|v| v == "true")
            || tag.as_deref().is_some_and(|t| t.contains("playstore"));
        let form_factor = FormFactor::classify(tag.as_deref(), &device_name);
        let disk_size = dir_size(&dir);
        let display_name = get("avd.ini.displayname").unwrap_or_else(|| name.replace('_', " "));
        Avd {
            name: name.to_string(),
            display_name,
            dir,
            api,
            abi,
            tag,
            device: Some(device_name).filter(|d| !d.is_empty()),
            resolution,
            ram_mb: get("hw.ramSize").and_then(|v| v.trim_end_matches(['M', 'm']).parse().ok()),
            density: get("hw.lcd.density").and_then(|v| v.parse().ok()),
            play_store,
            form_factor,
            disk_size,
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
        && !name.ends_with(['.', ' '])
        && !name.chars().any(char::is_control)
        && !name.contains([':', '/', '\\', '\0'])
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
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid AVD name: {name:?}"),
            ))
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
            let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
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
                Some(rel) => self
                    .root
                    .parent()
                    .map(|p| p.join(rel))
                    .unwrap_or_else(|| self.root.join(format!("{name}.avd"))),
                None => self.root.join(format!("{name}.avd")),
            },
        };
        let cfg = fs::read_to_string(dir.join("config.ini"))
            .map(|t| parse_ini(&t))
            .unwrap_or_default();
        Ok(Avd::from_parts(name, dir, &outer, cfg))
    }

    fn managed_avd(&self, name: &str) -> io::Result<Avd> {
        let avd = self.load(name)?;
        let expected = self.root.canonicalize()?.join(format!("{name}.avd"));
        if avd.dir.canonicalize()? != expected
            || avd.dir.join("config.ini").canonicalize()? != expected.join("config.ini")
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "AVD points outside its managed location",
            ));
        }
        Ok(avd)
    }

    /// Remove an AVD (ini + data directory).
    pub fn delete(&self, name: &str) -> io::Result<()> {
        let avd = self.managed_avd(name)?;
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
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("AVD {dst} already exists"),
            ));
        }
        let avd = self.managed_avd(src)?;
        let new_dir = self.root.join(format!("{dst}.avd"));
        fs::create_dir(&new_dir)?;
        let build = || -> io::Result<()> {
            copy_dir_filtered(&avd.dir, &new_dir)?;
            let cfg_path = new_dir.join("config.ini");
            if cfg_path.is_file() {
                let mut updates = BTreeMap::new();
                updates.insert("AvdId".to_string(), dst.to_string());
                updates.insert("avd.ini.displayname".to_string(), dst.replace('_', " "));
                update_ini_file(&cfg_path, &updates)?;
            }
            // The copy must not grab the original's Bluetooth dongle.
            if new_dir.join(crate::profile::FILE_NAME).is_file() {
                let mut p = crate::profile::Profile::load(&new_dir);
                p.reset_for_copy();
                p.save(&new_dir)?;
            }
            let outer = format!(
                "avd.ini.encoding=UTF-8\npath={}\npath.rel=avd/{dst}.avd\ntarget={}\n",
                new_dir.display(),
                fs::read_to_string(self.ini_path(src))
                    .ok()
                    .and_then(|t| parse_ini(&t).get("target").cloned())
                    .unwrap_or_default()
            );
            use std::io::Write;
            let mut ini = tempfile::NamedTempFile::new_in(&self.root)?;
            ini.write_all(outer.as_bytes())?;
            ini.persist_noclobber(self.ini_path(dst))?;
            Ok(())
        };
        if let Err(e) = build() {
            fs::remove_dir_all(&new_dir)?;
            return Err(e);
        }
        self.load(dst)
    }

    /// Update (or add) keys in an AVD's config.ini, preserving other lines.
    pub fn update_config(&self, name: &str, updates: &BTreeMap<String, String>) -> io::Result<()> {
        for (k, v) in updates {
            if k.is_empty() || k.contains(['=', '\n', '\r']) || v.contains(['\n', '\r']) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid config entry: {k:?}"),
                ));
            }
        }
        let avd = self.managed_avd(name)?;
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
        let avd = self.managed_avd(name)?;
        let snapshots = avd.dir.canonicalize()?.join("snapshots");
        if snapshots.canonicalize()? != snapshots {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "redirected snapshot directory",
            ));
        }
        fs::remove_dir_all(snapshots.join(snapshot))
    }
}

fn copy_dir_filtered(src: &Path, dst: &Path) -> io::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let n = name.to_string_lossy();
        if n == "snapshots"
            || n == "hardware-qemu.ini"
            || n.ends_with(".lock")
            || n == "multiinstance.lock"
        {
            continue;
        }
        let to = dst.join(&name);
        if entry.file_type()?.is_dir() {
            fs::create_dir(&to)?;
            copy_dir_filtered(&entry.path(), &to)?;
        } else if entry.file_type()?.is_file() {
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
            format!(
                "avd.ini.encoding=UTF-8\npath={}\npath.rel=avd/{name}.avd\ntarget=android-34\n",
                dir.display()
            ),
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
        assert_eq!(a.form_factor, FormFactor::Phone);
        assert!(a.disk_size > 0);
        assert!(!a.play_store);
        fs::remove_dir_all(&h).unwrap();
    }

    #[test]
    fn refuses_redirected_avd() {
        let h = tmp("redirect");
        make_avd(&h, "Original");
        fs::copy(h.join("Original.ini"), h.join("Alias.ini")).unwrap();
        assert!(AvdHome::new(&h).delete("Alias").is_err());
        assert!(h.join("Original.avd/config.ini").is_file());
        fs::remove_dir_all(h).unwrap();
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
        let mut prof = crate::profile::Profile::default();
        prof.bluetooth.enabled = true;
        prof.save(&h.join("Pixel_7.avd")).unwrap();
        let d = home.duplicate("Pixel_7", "Copy_1").unwrap();
        assert!(!crate::profile::Profile::load(&d.dir).bluetooth.enabled);
        assert!(
            crate::profile::Profile::load(&h.join("Pixel_7.avd"))
                .bluetooth
                .enabled
        );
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
    fn form_factor_version_and_size() {
        assert_eq!(
            FormFactor::classify(Some("android-tv"), "tv_1080p"),
            FormFactor::Tv
        );
        assert_eq!(
            FormFactor::classify(Some("android-wear"), "wearos_small_round"),
            FormFactor::Wear
        );
        assert_eq!(
            FormFactor::classify(Some("google_apis"), "pixel_tablet"),
            FormFactor::Tablet
        );
        assert_eq!(FormFactor::classify(None, "pixel_7"), FormFactor::Phone);
        assert_eq!(
            FormFactor::classify(Some("google-xr"), "xr_headset_device"),
            FormFactor::Xr
        );
        assert_eq!(
            FormFactor::classify(None, "xr_headset_device XR Headset"),
            FormFactor::Xr
        );
        assert_eq!(
            FormFactor::classify(None, "ai_glasses_device AI Glasses"),
            FormFactor::Xr
        );
        assert_eq!(
            FormFactor::classify(None, "pixel_fold Pixel Fold"),
            FormFactor::Phone
        );
        assert_eq!(
            FormFactor::classify(None, "7.6in Foldable"),
            FormFactor::Phone
        );
        assert_eq!(
            FormFactor::classify(None, "13.5in Freeform"),
            FormFactor::Tablet
        );
        assert_eq!(
            FormFactor::classify(Some("android-desktop"), "medium_desktop"),
            FormFactor::Desktop
        );
        assert_eq!(
            FormFactor::classify(
                Some("android-automotive-playstore"),
                "automotive_1024p_landscape"
            ),
            FormFactor::Automotive
        );
        // No false XR match on ordinary names.
        assert_eq!(
            FormFactor::classify(None, "nexus_5x Nexus 5X"),
            FormFactor::Phone
        );
        assert_eq!(
            FormFactor::ALL.map(|f| f.label()).join(","),
            "Phone,Tablet,Wear OS,Desktop,TV,Automotive,XR"
        );
        assert_eq!(api_label("34"), "API 34 (Android 14 UpsideDownCake)");
        assert_eq!(api_label("UpsideDownCake"), "API UpsideDownCake");
        assert_eq!(api_label("37.0"), "API 37.0 (Android 17 CinnamonBun)");
        assert_eq!(api_label("36.1"), "API 36.1 (Android 16 QPR2)");
        assert_eq!(api_label("37.2"), "API 37.2 (Android 17 minor release)");
        assert_eq!(api_label("99.1"), "API 99.1");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(10), "10 B");
    }

    #[test]
    fn api_from_target_cases() {
        assert_eq!(api_from_target("android-34").as_deref(), Some("34"));
        assert_eq!(
            api_from_target("system-images/android-UpsideDownCake/google_apis/x86_64/").as_deref(),
            Some("UpsideDownCake")
        );
        assert_eq!(api_from_target("foo"), None);
    }
}

//! devman's own settings for one AVD, kept next to it in `<avd>.avd/devman.json`
//! so `config.ini` only ever holds keys the Android tools know.

use serde_json::{json, Value};
use std::io;
use std::path::Path;

pub const FILE_NAME: &str = "devman.json";
const VERSION: u64 = 1;

/// ARM translation seen on a running device, valid for one system image build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmVerified {
    /// `image.sysdir.1` when checked.
    pub sysdir: String,
    /// `Pkg.Revision` of that image when checked.
    pub pkg_revision: Option<String>,
    /// Native bridge library (`libndk_translation.so`).
    pub bridge: String,
    /// Unix time of the check.
    pub at: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bluetooth {
    pub enabled: bool,
    /// Index of the USB dongle (`usb:<index>` for Bumble).
    pub usb_index: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Profile {
    pub arm_verified: Option<ArmVerified>,
    pub bluetooth: Bluetooth,
    /// Feature panel values (location presets, host microphone, ...).
    pub features: serde_json::Map<String, Value>,
}

impl Profile {
    /// Parse; a broken file or another format version gives the defaults.
    pub fn from_json(text: &str) -> Self {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        if v.get("version").and_then(Value::as_u64) != Some(VERSION) {
            return Self::default();
        }
        let s = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
        let arm_verified = v.get("arm_verified").and_then(|a| {
            Some(ArmVerified {
                sysdir: s(a, "sysdir")?,
                pkg_revision: s(a, "pkg_revision"),
                bridge: s(a, "bridge").filter(|b| crate::armcompat::valid_bridge_name(b))?,
                at: a.get("at").and_then(Value::as_u64).unwrap_or(0),
            })
        });
        let bluetooth = v
            .get("bluetooth")
            .map(|b| Bluetooth {
                enabled: b.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                usb_index: b
                    .get("usb_index")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok()),
            })
            .unwrap_or_default();
        let features = v
            .get("features")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        Self {
            arm_verified,
            bluetooth,
            features,
        }
    }

    pub fn to_json(&self) -> String {
        let arm = self.arm_verified.as_ref().map(|a| {
            json!({
                "sysdir": a.sysdir,
                "pkg_revision": a.pkg_revision,
                "bridge": a.bridge,
                "at": a.at,
            })
        });
        serde_json::to_string_pretty(&json!({
            "version": VERSION,
            "arm_verified": arm,
            "bluetooth": {
                "enabled": self.bluetooth.enabled,
                "usb_index": self.bluetooth.usb_index,
            },
            "features": self.features,
        }))
        .unwrap_or_default()
    }

    /// Defaults when the file is missing or unreadable.
    pub fn load(avd_dir: &Path) -> Self {
        std::fs::read_to_string(avd_dir.join(FILE_NAME))
            .map(|t| Self::from_json(&t))
            .unwrap_or_default()
    }

    /// Write atomically (temporary file in the same folder, then replace).
    pub fn save(&self, avd_dir: &Path) -> io::Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(avd_dir)?;
        io::Write::write_all(&mut tmp, self.to_json().as_bytes())?;
        tmp.persist(avd_dir.join(FILE_NAME)).map_err(|e| e.error)?;
        Ok(())
    }

    /// The recorded ARM check, if it still describes the image in use: same
    /// `image.sysdir.1` and same image revision. A missing revision on either
    /// side means the check must be repeated.
    pub fn arm_valid_for(&self, sysdir: &str, revision: Option<&str>) -> Option<&ArmVerified> {
        self.arm_verified.as_ref().filter(|a| {
            same_sysdir(&a.sysdir, sysdir)
                && a.pkg_revision.is_some()
                && a.pkg_revision.as_deref() == revision
        })
    }

    /// A copied AVD must not use the original's Bluetooth dongle.
    pub fn reset_for_copy(&mut self) {
        self.bluetooth.enabled = false;
    }

    pub fn feature_str(&self, key: &str) -> Option<&str> {
        self.features.get(key).and_then(Value::as_str)
    }

    pub fn feature_bool(&self, key: &str) -> bool {
        self.features
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn set_feature_bool(&mut self, key: &str, value: bool) {
        self.features.insert(key.to_string(), Value::Bool(value));
    }
}

fn same_sysdir(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_string();
    norm(a) == norm(b)
}

/// `Pkg.Revision` from a system image's `source.properties`.
pub fn image_revision(sdk_root: &Path, sysdir: &str) -> Option<String> {
    // sysdir is relative to the SDK root; never follow an absolute path or `..`.
    let rel = Path::new(sysdir);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    let text = std::fs::read_to_string(sdk_root.join(rel).join("source.properties")).ok()?;
    crate::ini::parse_ini(&text)
        .get("Pkg.Revision")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// `2026-12-03 08:50 UTC` from seconds since the Unix epoch.
pub fn format_time(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rem / 3600,
        (rem % 3600) / 60
    )
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("devman-prof-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn verified(rev: Option<&str>) -> Profile {
        Profile {
            arm_verified: Some(ArmVerified {
                sysdir: "system-images/android-36/google_apis_playstore/x86_64/".into(),
                pkg_revision: rev.map(str::to_string),
                bridge: "libndk_translation.so".into(),
                at: 1,
            }),
            ..Profile::default()
        }
    }

    #[test]
    fn formats_times() {
        assert_eq!(format_time(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_time(1_796_287_800), "2026-12-03 08:50 UTC");
        assert_eq!(format_time(951_782_400), "2000-02-29 00:00 UTC");
    }

    #[test]
    fn round_trip_and_atomic_save() {
        let d = tmp("rt");
        let mut p = verified(Some("7"));
        p.bluetooth = Bluetooth {
            enabled: true,
            usb_index: Some(1),
        };
        p.features.insert("mic".into(), json!(true));
        p.save(&d).unwrap();
        let back = Profile::load(&d);
        assert_eq!(back, p);
        assert!(back.feature_bool("mic"));
        // No temporary files left behind.
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn broken_or_other_version_gives_defaults() {
        assert_eq!(Profile::from_json("{not json"), Profile::default());
        assert_eq!(
            Profile::from_json(r#"{"version":2,"bluetooth":{"enabled":true}}"#),
            Profile::default()
        );
        assert_eq!(
            Profile::from_json(r#"{"bluetooth":{"enabled":true}}"#),
            Profile::default()
        );
        assert_eq!(Profile::load(Path::new("/nonexistent")), Profile::default());
        // A bridge name with a path is dropped.
        let p = Profile::from_json(
            r#"{"version":1,"arm_verified":{"sysdir":"s","pkg_revision":"1","bridge":"../x.so","at":1}}"#,
        );
        assert!(p.arm_verified.is_none());
    }

    #[test]
    fn arm_check_is_tied_to_image_and_revision() {
        let sysdir = "system-images/android-36/google_apis_playstore/x86_64/";
        let p = verified(Some("7"));
        assert!(p.arm_valid_for(sysdir, Some("7")).is_some());
        assert!(p
            .arm_valid_for(
                "system-images\\android-36\\google_apis_playstore\\x86_64",
                Some("7")
            )
            .is_some());
        // Same folder, updated image.
        assert!(p.arm_valid_for(sysdir, Some("8")).is_none());
        // Revision unknown now, or not recorded before.
        assert!(p.arm_valid_for(sysdir, None).is_none());
        assert!(verified(None).arm_valid_for(sysdir, None).is_none());
        // Another image.
        assert!(p
            .arm_valid_for("system-images/android-35/google_apis/x86_64/", Some("7"))
            .is_none());
    }

    #[test]
    fn copy_turns_bluetooth_off() {
        let mut p = Profile::default();
        p.bluetooth.enabled = true;
        p.bluetooth.usb_index = Some(0);
        p.reset_for_copy();
        assert!(!p.bluetooth.enabled);
        assert_eq!(p.bluetooth.usb_index, Some(0));
    }

    #[test]
    fn reads_image_revision() {
        let d = tmp("rev");
        let img = d.join("system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&img).unwrap();
        std::fs::write(
            img.join("source.properties"),
            "Pkg.Revision=7\nAndroidVersion.ApiLevel=36\n",
        )
        .unwrap();
        assert_eq!(
            image_revision(&d, "system-images/android-36/google_apis/x86_64/").as_deref(),
            Some("7")
        );
        assert_eq!(image_revision(&d, "../etc"), None);
        assert_eq!(image_revision(&d, "/etc"), None);
        std::fs::remove_dir_all(d).unwrap();
    }
}

//! Android SDK / AVD home resolution and tool detection.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Environment lookup abstraction (testable).
#[derive(Debug, Clone, Default)]
pub struct Env {
    vars: HashMap<String, String>,
    home: Option<PathBuf>,
    local_app_data: Option<PathBuf>,
    bundled_sdk: Option<PathBuf>,
}

impl Env {
    /// Snapshot of the real process environment.
    pub fn from_process() -> Self {
        let vars = std::env::vars().collect();
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let bundled_sdk = data_dir(
            local_app_data.as_deref(),
            home.as_deref(),
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .as_deref(),
        )
        .map(|d| d.join("sdk"));
        Self {
            vars,
            home,
            local_app_data,
            bundled_sdk,
        }
    }

    /// `<data dir>/sdk` — where the in-app installer puts the SDK.
    pub fn bundled_sdk_dir(&self) -> Option<&Path> {
        self.bundled_sdk.as_deref()
    }

    /// `<data dir>/jdk` — where the in-app installer puts the JDK.
    pub fn bundled_jdk_dir(&self) -> Option<PathBuf> {
        self.bundled_sdk
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.join("jdk"))
    }

    pub fn with_bundled_sdk(mut self, dir: impl Into<PathBuf>) -> Self {
        self.bundled_sdk = Some(dir.into());
        self
    }

    pub fn for_test(
        vars: &[(&str, &str)],
        home: Option<&str>,
        local_app_data: Option<&str>,
    ) -> Self {
        Self {
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            home: home.map(PathBuf::from),
            local_app_data: local_app_data.map(PathBuf::from),
            bundled_sdk: None,
        }
    }

    fn get(&self, key: &str) -> Option<PathBuf> {
        self.vars
            .get(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

/// Per-user data directory for devman (downloaded SDK/JDK):
/// Windows `%LOCALAPPDATA%\devman`, otherwise `$XDG_DATA_HOME/devman` or `~/.local/share/devman`.
pub fn data_dir(
    local_app_data: Option<&Path>,
    home: Option<&Path>,
    xdg_data_home: Option<&Path>,
) -> Option<PathBuf> {
    if cfg!(windows) {
        local_app_data.map(|d| d.join("devman"))
    } else {
        xdg_data_home
            .map(|d| d.join("devman"))
            .or_else(|| home.map(|h| h.join(".local").join("share").join("devman")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SdkSource {
    Argument,
    AndroidHome,
    AndroidSdkRoot,
    Bundled,
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdkLocation {
    pub path: PathBuf,
    pub source: SdkSource,
}

/// Resolution order: explicit arg → ANDROID_HOME → ANDROID_SDK_ROOT →
/// `<data dir>/sdk` (if present) → OS default.
pub fn resolve_sdk(arg: Option<&Path>, env: &Env, windows: bool) -> Option<SdkLocation> {
    if let Some(p) = arg {
        return Some(SdkLocation {
            path: p.to_path_buf(),
            source: SdkSource::Argument,
        });
    }
    let bundled = env.bundled_sdk.as_ref().filter(|p| p.is_dir());
    // A stale env var must not hide an SDK installed by devman.
    let usable = |p: &PathBuf| bundled.is_none() || p.is_dir();
    if let Some(p) = env.get("ANDROID_HOME").filter(usable) {
        return Some(SdkLocation {
            path: p,
            source: SdkSource::AndroidHome,
        });
    }
    if let Some(p) = env.get("ANDROID_SDK_ROOT").filter(usable) {
        return Some(SdkLocation {
            path: p,
            source: SdkSource::AndroidSdkRoot,
        });
    }
    if let Some(p) = bundled {
        return Some(SdkLocation {
            path: p.clone(),
            source: SdkSource::Bundled,
        });
    }
    let default = if windows {
        env.local_app_data
            .as_ref()
            .map(|d| d.join("Android").join("Sdk"))
    } else {
        env.home.as_ref().map(|h| h.join("Android").join("Sdk"))
    };
    default.map(|path| SdkLocation {
        path,
        source: SdkSource::Default,
    })
}

/// Resolution order: ANDROID_AVD_HOME → ANDROID_USER_HOME/avd → ~/.android/avd.
pub fn resolve_avd_home(env: &Env) -> Option<PathBuf> {
    if let Some(p) = env.get("ANDROID_AVD_HOME") {
        return Some(p);
    }
    if let Some(p) = env.get("ANDROID_USER_HOME") {
        return Some(p.join("avd"));
    }
    env.home.as_ref().map(|h| h.join(".android").join("avd"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Adb,
    Emulator,
    AvdManager,
    SdkManager,
}

impl Tool {
    pub const ALL: [Tool; 4] = [
        Tool::Adb,
        Tool::Emulator,
        Tool::AvdManager,
        Tool::SdkManager,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Adb => "adb",
            Tool::Emulator => "emulator",
            Tool::AvdManager => "avdmanager",
            Tool::SdkManager => "sdkmanager",
        }
    }

    /// Candidate paths relative to the SDK root, in priority order.
    pub fn candidates(self, windows: bool) -> Vec<PathBuf> {
        let ext = |stem: &str, win_ext: &str| {
            if windows {
                format!("{stem}.{win_ext}")
            } else {
                stem.to_string()
            }
        };
        match self {
            Tool::Adb => vec![Path::new("platform-tools").join(ext("adb", "exe"))],
            Tool::Emulator => vec![Path::new("emulator").join(ext("emulator", "exe"))],
            Tool::AvdManager | Tool::SdkManager => {
                let n = self.name();
                ["latest", ""]
                    .iter()
                    .map(|v| {
                        let mut p = PathBuf::from("cmdline-tools");
                        if !v.is_empty() {
                            p.push(v);
                        }
                        p.join("bin").join(ext(n, "bat"))
                    })
                    .chain(std::iter::once(
                        PathBuf::from("tools").join("bin").join(ext(n, "bat")),
                    ))
                    .collect()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolStatus {
    pub tool: Tool,
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostics {
    pub sdk: Option<SdkLocation>,
    pub sdk_exists: bool,
    pub avd_home: Option<PathBuf>,
    pub avd_home_exists: bool,
    pub tools: Vec<ToolStatus>,
}

impl Diagnostics {
    pub fn detect(arg: Option<&Path>, env: &Env) -> Self {
        Self::detect_for(arg, env, cfg!(windows))
    }

    pub fn detect_for(arg: Option<&Path>, env: &Env, windows: bool) -> Self {
        let sdk = resolve_sdk(arg, env, windows);
        let sdk_exists = sdk.as_ref().is_some_and(|s| s.path.is_dir());
        let avd_home = resolve_avd_home(env);
        let avd_home_exists = avd_home.as_ref().is_some_and(|p| p.is_dir());
        let tools = Tool::ALL
            .iter()
            .map(|&tool| {
                let path = sdk.as_ref().and_then(|s| {
                    tool.candidates(windows)
                        .into_iter()
                        .map(|c| s.path.join(c))
                        .find(|p| p.is_file())
                });
                ToolStatus { tool, path }
            })
            .collect();
        Self {
            sdk,
            sdk_exists,
            avd_home,
            avd_home_exists,
            tools,
        }
    }

    pub fn tool(&self, tool: Tool) -> Option<&Path> {
        self.tools
            .iter()
            .find(|t| t.tool == tool)
            .and_then(|t| t.path.as_deref())
    }

    /// Human-readable hints for problems found.
    pub fn problems(&self) -> Vec<String> {
        let mut v = Vec::new();
        match &self.sdk {
            None => v.push("Android SDK の場所を決定できません。--sdk か ANDROID_HOME を設定してください。".into()),
            Some(s) if !self.sdk_exists => v.push(format!(
                "Android SDK が見つかりません: {}（ANDROID_HOME を設定するか SDK をインストールしてください）",
                s.path.display()
            )),
            _ => {}
        }
        if self.sdk_exists {
            for t in &self.tools {
                if t.path.is_none() {
                    v.push(format!(
                        "{} が見つかりません（SDK Manager から導入してください）",
                        t.tool.name()
                    ));
                }
            }
        }
        if !self.avd_home_exists {
            v.push("AVD ホームが存在しません（AVD が未作成の可能性があります）".into());
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn sdk_order() {
        let env = Env::for_test(
            &[("ANDROID_HOME", "/a"), ("ANDROID_SDK_ROOT", "/b")],
            Some("/h"),
            None,
        );
        assert_eq!(
            resolve_sdk(Some(Path::new("/x")), &env, false)
                .unwrap()
                .path,
            PathBuf::from("/x")
        );
        assert_eq!(
            resolve_sdk(None, &env, false).unwrap().source,
            SdkSource::AndroidHome
        );
        let env = Env::for_test(&[("ANDROID_SDK_ROOT", "/b")], Some("/h"), None);
        assert_eq!(
            resolve_sdk(None, &env, false).unwrap().source,
            SdkSource::AndroidSdkRoot
        );
        let env = Env::for_test(&[("ANDROID_HOME", "")], Some("/h"), None);
        assert_eq!(
            resolve_sdk(None, &env, false).unwrap().path,
            PathBuf::from("/h/Android/Sdk")
        );
    }

    #[test]
    fn bundled_sdk_precedes_default_but_not_env() {
        let dir = std::env::temp_dir().join(format!("devman-bundled-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let env = Env::for_test(&[], Some("/h"), None).with_bundled_sdk(&dir);
        assert_eq!(
            resolve_sdk(None, &env, false).unwrap().source,
            SdkSource::Bundled
        );
        let existing = dir.to_str().unwrap();
        let other = std::env::temp_dir();
        let env = Env::for_test(
            &[("ANDROID_HOME", other.to_str().unwrap())],
            Some("/h"),
            None,
        )
        .with_bundled_sdk(existing);
        assert_eq!(
            resolve_sdk(None, &env, false).unwrap().source,
            SdkSource::AndroidHome
        );
        let env = Env::for_test(&[("ANDROID_HOME", "/nonexistent/x")], Some("/h"), None)
            .with_bundled_sdk(existing);
        assert_eq!(
            resolve_sdk(None, &env, false).unwrap().source,
            SdkSource::Bundled
        );
        let env = Env::for_test(&[], Some("/h"), None).with_bundled_sdk(dir.join("missing"));
        assert_eq!(
            resolve_sdk(None, &env, false).unwrap().source,
            SdkSource::Default
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn data_dir_per_platform() {
        let d = data_dir(Some(Path::new("C:/L")), Some(Path::new("/h")), None).unwrap();
        if cfg!(windows) {
            assert_eq!(d, PathBuf::from("C:/L/devman"));
        } else {
            assert_eq!(d, PathBuf::from("/h/.local/share/devman"));
            assert_eq!(
                data_dir(None, Some(Path::new("/h")), Some(Path::new("/x"))).unwrap(),
                PathBuf::from("/x/devman")
            );
        }
    }

    #[test]
    fn sdk_windows_default() {
        let env = Env::for_test(&[], None, Some("C:/Users/u/AppData/Local"));
        let s = resolve_sdk(None, &env, true).unwrap();
        assert_eq!(
            s.path,
            PathBuf::from("C:/Users/u/AppData/Local/Android/Sdk")
        );
        assert!(resolve_sdk(None, &Env::default(), false).is_none());
    }

    #[test]
    fn avd_home_order() {
        let env = Env::for_test(
            &[("ANDROID_AVD_HOME", "/avd"), ("ANDROID_USER_HOME", "/u")],
            Some("/h"),
            None,
        );
        assert_eq!(resolve_avd_home(&env).unwrap(), PathBuf::from("/avd"));
        let env = Env::for_test(&[("ANDROID_USER_HOME", "/u")], Some("/h"), None);
        assert_eq!(resolve_avd_home(&env).unwrap(), PathBuf::from("/u/avd"));
        let env = Env::for_test(&[], Some("/h"), None);
        assert_eq!(
            resolve_avd_home(&env).unwrap(),
            PathBuf::from("/h/.android/avd")
        );
    }

    #[test]
    fn detects_tools_in_fake_sdk() {
        let dir = std::env::temp_dir().join(format!("devman-sdk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("platform-tools")).unwrap();
        fs::write(dir.join("platform-tools/adb"), "").unwrap();
        fs::create_dir_all(dir.join("cmdline-tools/latest/bin")).unwrap();
        fs::write(dir.join("cmdline-tools/latest/bin/avdmanager"), "").unwrap();
        let d = Diagnostics::detect_for(Some(&dir), &Env::default(), false);
        assert!(d.sdk_exists);
        assert!(d.tool(Tool::Adb).is_some());
        assert!(d.tool(Tool::AvdManager).is_some());
        assert!(d.tool(Tool::Emulator).is_none());
        assert!(d.problems().iter().any(|p| p.contains("emulator")));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn windows_candidates_use_exe_bat() {
        assert!(Tool::Adb.candidates(true)[0]
            .to_string_lossy()
            .ends_with("adb.exe"));
        assert!(Tool::AvdManager.candidates(true)[0]
            .to_string_lossy()
            .ends_with("avdmanager.bat"));
    }

    #[test]
    fn missing_sdk_reported() {
        let d =
            Diagnostics::detect_for(Some(Path::new("/nonexistent/sdk")), &Env::default(), false);
        assert!(!d.sdk_exists);
        assert!(!d.problems().is_empty());
    }
}

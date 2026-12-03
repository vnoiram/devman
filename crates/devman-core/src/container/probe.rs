//! Host checks for the container backend (C1–C6). Read only: nothing on the
//! host is changed, nothing is installed, the WSL kernel is never replaced.

use super::{wsl_plain, Wsl};
use crate::backend::Availability;
use crate::runner::CommandRunner;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const TTL_SECS: u64 = 600;
const CACHE_FILE: &str = "container-probe.json";

/// One condition and its result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub id: &'static str,
    pub ok: bool,
    /// Blocking when not ok (C5's scrcpy and C6 without translation are not).
    pub required: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub distro: String,
    pub translation: bool,
    pub checks: Vec<Check>,
    /// Docker Engine id, when reachable and local.
    pub engine: Option<String>,
    pub at: u64,
}

/// What the caller already knows about the SDK side.
#[derive(Debug, Clone, Default)]
pub struct ProbeInput {
    pub distro: String,
    pub translation: bool,
    pub adb: bool,
    pub scrcpy: Option<PathBuf>,
    /// API 36 x86_64 Google APIs / Play image installed (C6).
    pub arm_image: bool,
}

pub const BINDER_HELP: &str = "binder を有効にした WSL2 カーネルが必要です（CONFIG_ANDROID_BINDER_IPC / CONFIG_ANDROID_BINDERFS / CONFIG_ANDROID_BINDER_DEVICES=\"binder,hwbinder,vndbinder\" / CONFIG_DMABUF_HEAPS）。カーネルをビルドし、%UserProfile%\\.wslconfig の [wsl2] に kernel=<パス> を書いて wsl --shutdown してください。devman は自動では差し替えません";

impl ProbeResult {
    pub fn availability(&self) -> Availability {
        if let Some(c) = self.checks.iter().find(|c| c.id == "C1" && !c.ok) {
            return Availability::Unsupported(c.detail.clone());
        }
        let missing: Vec<String> = self
            .checks
            .iter()
            .filter(|c| c.required && !c.ok)
            .map(|c| format!("{}: {}", c.id, c.detail))
            .collect();
        if missing.is_empty() && self.engine.is_some() {
            Availability::Ready
        } else if missing.is_empty() {
            Availability::NeedsSetup(vec!["Docker Engine を確認できません".into()])
        } else {
            Availability::NeedsSetup(missing)
        }
    }

    /// Lines for the diagnostics view.
    pub fn lines(&self) -> Vec<String> {
        self.checks
            .iter()
            .map(|c| {
                let mark = if c.ok {
                    "✓"
                } else if c.required {
                    "✕"
                } else {
                    "△"
                };
                format!("{mark} {} {}", c.id, c.detail)
            })
            .collect()
    }

    fn to_json(&self) -> Value {
        json!({
            "distro": self.distro,
            "translation": self.translation,
            "engine": self.engine,
            "at": self.at,
            "checks": self.checks.iter().map(|c| json!({
                "id": c.id, "ok": c.ok, "required": c.required, "detail": c.detail,
            })).collect::<Vec<_>>(),
        })
    }

    fn from_json(v: &Value) -> Option<Self> {
        const IDS: [&str; 6] = ["C1", "C2", "C3", "C4", "C5", "C6"];
        let checks = v
            .get("checks")?
            .as_array()?
            .iter()
            .map(|c| {
                let id = c.get("id")?.as_str()?;
                Some(Check {
                    id: IDS.iter().find(|x| **x == id)?,
                    ok: c.get("ok")?.as_bool()?,
                    required: c.get("required")?.as_bool()?,
                    detail: c.get("detail")?.as_str()?.to_string(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            distro: v.get("distro")?.as_str()?.to_string(),
            translation: v.get("translation")?.as_bool()?,
            engine: v.get("engine").and_then(Value::as_str).map(str::to_string),
            at: v.get("at")?.as_u64()?,
            checks,
        })
    }
}

/// `wsl.exe -l -v` → (name, state, version). The default distro is marked `*`.
pub fn parse_wsl_list(out: &str) -> Vec<(String, String, u32)> {
    out.lines()
        .skip(1)
        .filter_map(|l| {
            let l = l.trim().trim_start_matches('*').trim();
            let mut parts: Vec<&str> = l.split_whitespace().collect();
            let ver: u32 = parts.pop()?.parse().ok()?;
            let state = parts.pop()?.to_string();
            let name = parts.join(" ");
            (!name.is_empty()).then_some((name, state, ver))
        })
        .collect()
}

/// Default distribution (`*`) of `wsl.exe -l -v`.
pub fn default_distro(out: &str) -> Option<String> {
    let line = out
        .lines()
        .skip(1)
        .find(|l| l.trim_start().starts_with('*'))?;
    parse_wsl_list(&format!("h\n{line}"))
        .into_iter()
        .next()
        .map(|d| d.0)
}

/// Driver of the active buildx builder (`docker buildx inspect`).
pub fn parse_buildx_driver(out: &str) -> Option<String> {
    out.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == "Driver").then(|| v.trim().to_string())
    })
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn check(id: &'static str, ok: bool, required: bool, detail: impl Into<String>) -> Check {
    Check {
        id,
        ok,
        required,
        detail: detail.into(),
    }
}

/// Docker side of C4: reachable, local (unix socket), same kernel as the
/// distribution, local builder. Returns the engine id when all hold.
fn docker_check(w: &Wsl) -> Result<String, String> {
    // Podman's docker shim answers most queries but has no engine ID, no
    // docker context and its own build driver.
    if let Ok(v) = w.docker(&["--version"]) {
        if v.stdout.to_ascii_lowercase().contains("podman") {
            return Err(
                "docker コマンドが Podman を指しています。Podman は対象外です（Docker Engine を導入してください）"
                    .into(),
            );
        }
    }
    let ver = w
        .docker(&["version", "--format", "{{.Server.Version}}"])
        .map_err(|e| e.to_string())?;
    if !ver.success() || ver.stdout.trim().is_empty() {
        return Err("ディストリビューション内で Docker Engine に接続できません（Docker の導入・起動を確認してください）".into());
    }
    let host = w
        .docker(&[
            "context",
            "inspect",
            "--format",
            "{{.Endpoints.docker.Host}}",
        ])
        .map_err(|e| e.to_string())?;
    let host = host.stdout.trim().to_string();
    if !host.starts_with("unix://") {
        return Err(format!(
            "Docker の接続先がローカルではありません（{}）。WSL 内のローカル Engine に切り替えてください",
            if host.is_empty() { "不明" } else { &host }
        ));
    }
    let info = w
        .docker(&["info", "--format", "{{.ID}}|{{.KernelVersion}}"])
        .map_err(|e| e.to_string())?;
    let (id, kernel) = info
        .stdout
        .trim()
        .split_once('|')
        .map(|(a, b)| (a.trim().to_string(), b.trim().to_string()))
        .ok_or("docker info を読めません")?;
    let uname = w.exec(&["uname", "-r"]).map_err(|e| e.to_string())?;
    if id.is_empty() || kernel != uname.stdout.trim() {
        return Err(
            "Docker Engine のカーネルがこの WSL2 と異なります（別ホストの Engine の可能性）".into(),
        );
    }
    if let Ok(b) = w.docker(&["buildx", "inspect"]) {
        if b.success() {
            match parse_buildx_driver(&b.stdout).as_deref() {
                None | Some("docker") => {}
                Some(d) => return Err(format!("ビルダーがローカルではありません（driver: {d}）。`docker buildx use default` で切り替えてください")),
            }
        }
    }
    Ok(id)
}

/// Run C1–C6.
pub fn probe(runner: &dyn CommandRunner, wsl_exe: &Path, input: &ProbeInput) -> ProbeResult {
    let mut checks = Vec::new();
    let mut engine = None;
    let windows = cfg!(all(windows, target_arch = "x86_64"));
    let status = if windows {
        wsl_plain(runner, wsl_exe, &["--status"])
            .ok()
            .filter(|o| o.success())
    } else {
        None
    };
    let c1 = status.is_some();
    checks.push(check(
        "C1",
        c1,
        true,
        if c1 {
            "WSL2 が使えます".to_string()
        } else if windows {
            "WSL2 が使えません（wsl --install で導入してください）".to_string()
        } else {
            "x86_64 の Windows でのみ使えます".to_string()
        },
    ));
    if c1 {
        let list = wsl_plain(runner, wsl_exe, &["-l", "-v"])
            .map(|o| parse_wsl_list(&o.stdout))
            .unwrap_or_default();
        let d = list.iter().find(|d| d.0 == input.distro);
        let c2 = matches!(d, Some((_, _, 2)));
        checks.push(check(
            "C2",
            c2,
            true,
            match d {
                _ if input.distro.is_empty() => {
                    "ディストリビューションを設定で選んでください".to_string()
                }
                None => format!("{} がありません", input.distro),
                Some((_, _, 2)) => format!("{} (WSL2)", input.distro),
                Some(_) => format!(
                    "{} は WSL1 です（wsl --set-version {} 2）",
                    input.distro, input.distro
                ),
            },
        ));
        if c2 {
            let w = Wsl {
                runner,
                exe: wsl_exe.to_path_buf(),
                distro: input.distro.clone(),
            };
            // Fixed command, no user input inside.
            let c3 = w
                .exec(&[
                    "sh",
                    "-c",
                    "grep -qw binder /proc/filesystems || ls /dev/binderfs",
                ])
                .map(|o| o.success())
                .unwrap_or(false);
            checks.push(check(
                "C3",
                c3,
                true,
                if c3 {
                    "binder が使えます"
                } else {
                    BINDER_HELP
                },
            ));
            match docker_check(&w) {
                Ok(id) => {
                    checks.push(check("C4", true, true, "ローカルの Docker Engine"));
                    engine = Some(id);
                }
                Err(e) => checks.push(check("C4", false, true, e)),
            }
        }
    }
    checks.push(check(
        "C5",
        input.adb,
        true,
        if input.adb {
            "adb があります"
        } else {
            "adb がありません（SDK をセットアップしてください）"
        },
    ));
    checks.push(check(
        "C5",
        input.scrcpy.is_some(),
        false,
        match &input.scrcpy {
            Some(p) => format!("scrcpy: {}", p.display()),
            None => "scrcpy が無いため画面を表示できません（adb だけで使えます）".into(),
        },
    ));
    checks.push(check(
        "C6",
        input.arm_image,
        input.translation,
        if input.arm_image {
            "ARM 変換のもとになる API 36 x86_64 イメージがあります"
        } else {
            "ARM 変換には API 36 x86_64 Google APIs / Play イメージが必要です（変換なしなら作成可能）"
        },
    ));
    ProbeResult {
        distro: input.distro.clone(),
        translation: input.translation,
        checks,
        engine,
        at: now(),
    }
}

/// scrcpy: configured path, then PATH.
pub fn find_scrcpy(configured: &str) -> Option<PathBuf> {
    let c = configured.trim();
    if !c.is_empty() {
        let p = PathBuf::from(c);
        return (p.is_absolute() && p.is_file()).then_some(p);
    }
    let name = if cfg!(windows) {
        "scrcpy.exe"
    } else {
        "scrcpy"
    };
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .filter(|d| d.is_absolute())
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    })
}

/// Probe results cached per (distro, translation) for `TTL_SECS`.
pub struct ProbeCache {
    pub path: PathBuf,
}

impl ProbeCache {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("cache").join(CACHE_FILE),
        }
    }

    fn read_all(&self) -> Vec<ProbeResult> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(ProbeResult::from_json)
            .collect()
    }

    pub fn get(&self, distro: &str, translation: bool, now: u64) -> Option<ProbeResult> {
        self.read_all().into_iter().find(|r| {
            r.distro == distro
                && r.translation == translation
                && r.at <= now
                && now - r.at < TTL_SECS
        })
    }

    pub fn put(&self, r: &ProbeResult) -> std::io::Result<()> {
        let now = r.at;
        let mut all: Vec<ProbeResult> = self
            .read_all()
            .into_iter()
            .filter(|x| !(x.distro == r.distro && x.translation == r.translation))
            .filter(|x| x.at <= now && now - x.at < TTL_SECS)
            .collect();
        all.push(r.clone());
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let v = Value::Array(all.iter().map(ProbeResult::to_json).collect());
        let mut tmp =
            tempfile::NamedTempFile::new_in(self.path.parent().unwrap_or(Path::new(".")))?;
        std::io::Write::write_all(&mut tmp, v.to_string().as_bytes())?;
        tmp.persist(&self.path).map_err(|e| e.error)?;
        Ok(())
    }

    pub fn clear(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Cached probe, or a fresh one (stored).
pub fn probe_cached(
    runner: &dyn CommandRunner,
    wsl_exe: &Path,
    data_dir: &Path,
    input: &ProbeInput,
) -> ProbeResult {
    let cache = ProbeCache::new(data_dir);
    if let Some(r) = cache.get(&input.distro, input.translation, now()) {
        // SDK-side facts change without the host changing: refresh them.
        let fresh = |r: ProbeResult| -> ProbeResult {
            let mut r = r;
            for c in r.checks.iter_mut() {
                if c.id == "C5" && c.required {
                    c.ok = input.adb;
                }
                if c.id == "C6" {
                    c.ok = input.arm_image;
                }
            }
            r
        };
        return fresh(r);
    }
    let r = probe(runner, wsl_exe, input);
    let _ = cache.put(&r);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Output;
    use std::io;

    #[test]
    fn parses_wsl_lists_in_utf8_and_utf16() {
        let out = "  NAME            STATE           VERSION\n* Ubuntu-24.04    Running         2\n  docker-desktop  Stopped         2\n  Old             Stopped         1\n";
        let l = parse_wsl_list(out);
        assert_eq!(l[0], ("Ubuntu-24.04".into(), "Running".into(), 2));
        assert_eq!(l[2].2, 1);
        assert_eq!(default_distro(out).as_deref(), Some("Ubuntu-24.04"));
        let utf16: String = out.chars().flat_map(|c| [c, '\0']).collect();
        assert_eq!(parse_wsl_list(&super::super::decode_wsl(&utf16)), l);
        assert_eq!(
            parse_buildx_driver("Name: x\nDriver: remote\n").as_deref(),
            Some("remote")
        );
    }

    struct FakeHost {
        binder: bool,
        docker_host: &'static str,
        kernel: &'static str,
        driver: &'static str,
        client: &'static str,
    }

    impl CommandRunner for FakeHost {
        fn run_with_input(&self, _: &Path, args: &[String], _: &str) -> io::Result<Output> {
            let a = args.join(" ");
            let ok = |s: &str| {
                Ok(Output {
                    status: 0,
                    stdout: s.into(),
                    stderr: String::new(),
                })
            };
            if a == "--status" {
                return ok("Default Version: 2");
            }
            if a == "-l -v" {
                return ok("  NAME STATE VERSION\n* Ubuntu Running 2\n");
            }
            if a.contains("/proc/filesystems") {
                return Ok(Output {
                    status: i32::from(!self.binder),
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            if a.ends_with("docker --version") {
                return ok(self.client);
            }
            if a.contains("docker version") {
                return ok("28.0.1\n");
            }
            if a.contains("context inspect") {
                return ok(self.docker_host);
            }
            if a.contains("docker info") {
                return ok("ENG1|6.6.87.2-microsoft-standard-WSL2\n");
            }
            if a.ends_with("uname -r") {
                return ok(&format!("{}\n", self.kernel));
            }
            if a.contains("buildx inspect") {
                return ok(&format!("Name: default\nDriver: {}\n", self.driver));
            }
            ok("")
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

    fn host() -> FakeHost {
        FakeHost {
            binder: true,
            docker_host: "unix:///var/run/docker.sock",
            kernel: "6.6.87.2-microsoft-standard-WSL2",
            driver: "docker",
            client: "Docker version 28.0.1, build 068a01e\n",
        }
    }

    fn input(translation: bool) -> ProbeInput {
        ProbeInput {
            distro: "Ubuntu".into(),
            translation,
            adb: true,
            scrcpy: None,
            arm_image: false,
        }
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn host_conditions() {
        let exe = Path::new("wsl.exe");
        let r = probe(&host(), exe, &input(false));
        assert_eq!(r.availability(), Availability::Ready, "{:?}", r.lines());
        assert_eq!(r.engine.as_deref(), Some("ENG1"));
        // Translation needs the API 36 image.
        assert!(!probe(&host(), exe, &input(true)).availability().is_ready());
        let no_binder = FakeHost {
            binder: false,
            ..host()
        };
        assert_eq!(
            probe(&no_binder, exe, &input(false)).availability().code(),
            1
        );
        let remote = FakeHost {
            docker_host: "tcp://10.0.0.5:2376",
            ..host()
        };
        assert!(!probe(&remote, exe, &input(false)).availability().is_ready());
        let other_kernel = FakeHost {
            kernel: "5.15",
            ..host()
        };
        assert!(!probe(&other_kernel, exe, &input(false))
            .availability()
            .is_ready());
        let cloud = FakeHost {
            driver: "cloud",
            ..host()
        };
        assert!(!probe(&cloud, exe, &input(false)).availability().is_ready());
    }

    #[cfg(not(all(windows, target_arch = "x86_64")))]
    #[test]
    fn unsupported_off_windows() {
        let r = probe(&host(), Path::new("wsl.exe"), &input(false));
        assert_eq!(r.availability().code(), 2);
    }

    #[test]
    fn docker_conditions() {
        let w = |h: &FakeHost| {
            docker_check(&Wsl {
                runner: h,
                exe: "wsl.exe".into(),
                distro: "Ubuntu".into(),
            })
        };
        assert_eq!(w(&host()).unwrap(), "ENG1");
        assert!(w(&FakeHost {
            docker_host: "tcp://10.0.0.5:2376",
            ..host()
        })
        .is_err());
        assert!(w(&FakeHost {
            docker_host: "",
            ..host()
        })
        .is_err());
        assert!(w(&FakeHost {
            kernel: "5.15",
            ..host()
        })
        .is_err());
        assert!(w(&FakeHost {
            driver: "remote",
            ..host()
        })
        .is_err());
        let podman = w(&FakeHost {
            client: "podman version 6.2.1\n",
            ..host()
        })
        .unwrap_err();
        assert!(podman.contains("Podman"), "{podman}");
    }

    #[test]
    fn availability_rules() {
        let mk = |checks: Vec<Check>, engine: Option<&str>| ProbeResult {
            distro: "U".into(),
            translation: false,
            checks,
            engine: engine.map(str::to_string),
            at: 0,
        };
        let ok = |id| check(id, true, true, "");
        let r = mk(
            vec![
                ok("C1"),
                ok("C2"),
                ok("C3"),
                ok("C4"),
                check("C5", false, false, "no scrcpy"),
            ],
            Some("E"),
        );
        assert!(r.availability().is_ready());
        let r = mk(
            vec![ok("C1"), check("C3", false, true, "binder")],
            Some("E"),
        );
        assert_eq!(
            r.availability(),
            Availability::NeedsSetup(vec!["C3: binder".into()])
        );
        let r = mk(vec![check("C1", false, true, "no wsl")], None);
        assert_eq!(r.availability(), Availability::Unsupported("no wsl".into()));
    }

    #[test]
    fn cache_expires_and_is_keyed() {
        let dir = tempfile::tempdir().unwrap();
        let c = ProbeCache::new(dir.path());
        let r = ProbeResult {
            distro: "Ubuntu".into(),
            translation: true,
            checks: vec![check("C3", true, true, "binder")],
            engine: Some("E".into()),
            at: 1000,
        };
        c.put(&r).unwrap();
        assert_eq!(c.get("Ubuntu", true, 1000 + TTL_SECS - 1), Some(r.clone()));
        assert_eq!(c.get("Ubuntu", true, 1000 + TTL_SECS), None);
        assert_eq!(c.get("Ubuntu", false, 1001), None);
        assert_eq!(c.get("Other", true, 1001), None);
        // A clock that went backwards does not keep a result forever.
        assert_eq!(c.get("Ubuntu", true, 999), None);
        std::fs::write(&c.path, "garbage").unwrap();
        assert_eq!(c.get("Ubuntu", true, 1001), None);
    }
}

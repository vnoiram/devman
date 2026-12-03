//! In-app SDK setup: fetch Google's repository manifest, show the license,
//! download the command-line tools and install SDK packages into a local root.

use crate::runner::CommandRunner;
use crate::settings::SizeBudget;
use sha1::{Digest, Sha1};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub const BASE_URL: &str = "https://dl.google.com/android/repository/";
pub const MANIFEST_URL: &str = "https://dl.google.com/android/repository/repository2-3.xml";
pub const LICENSE_ID: &str = "android-sdk-license";

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// HTTP abstraction (mockable in tests).
pub trait Downloader: Send + Sync {
    fn get_text(&self, url: &str) -> io::Result<String>;
    /// Download to `dest`, reporting `(downloaded, total)` bytes. Fails (and
    /// removes `dest`) once more than `max_bytes` would be written.
    fn download(
        &self,
        url: &str,
        dest: &Path,
        max_bytes: u64,
        on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> io::Result<()>;
}

fn too_large(max_bytes: u64) -> io::Error {
    err(format!(
        "ダウンロードが上限（{:.1} MB）を超えたため中止しました",
        max_bytes as f64 / 1_048_576.0
    ))
}

#[derive(Debug, Default, Clone, Copy)]
pub struct UreqDownloader;

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        // Never follow a redirect (or a URL) down to plain HTTP.
        .https_only(true)
        .timeout_connect(std::time::Duration::from_secs(20))
        .timeout_read(std::time::Duration::from_secs(60))
        .build()
}

impl Downloader for UreqDownloader {
    fn get_text(&self, url: &str) -> io::Result<String> {
        agent()
            .get(url)
            .call()
            .map_err(|e| err(format!("取得失敗: {e}")))?
            .into_string()
    }

    fn download(
        &self,
        url: &str,
        dest: &Path,
        max_bytes: u64,
        on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> io::Result<()> {
        let resp = agent()
            .get(url)
            .call()
            .map_err(|e| err(format!("ダウンロード失敗: {e}")))?;
        let total = resp
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok());
        if total.is_some_and(|t| t > max_bytes) {
            return Err(too_large(max_bytes));
        }
        let mut reader = resp.into_reader();
        let mut file = fs::File::create(dest)?;
        let result = (|| {
            let mut buf = vec![0u8; 64 * 1024];
            let (mut done, mut last) = (0u64, 0u64);
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                done += n as u64;
                if done > max_bytes {
                    return Err(too_large(max_bytes));
                }
                file.write_all(&buf[..n])?;
                if done - last >= 512 * 1024 {
                    last = done;
                    on_progress(done, total);
                }
            }
            on_progress(done, total);
            file.sync_all()
        })();
        if result.is_err() {
            drop(file);
            let _ = fs::remove_file(dest);
        }
        result
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    pub url: String,
    pub size: u64,
    pub sha1: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub license_text: String,
    pub cmdline_tools: Archive,
}

pub fn host_os() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macosx"
    } else {
        "linux"
    }
}

fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let i = s.find(start)? + start.len();
    let j = s[i..].find(end)? + i;
    Some(&s[i..j])
}

fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    // `<name ...>value</name>`
    let open = s.find(&format!("<{name}"))?;
    let gt = s[open..].find('>')? + open + 1;
    let end = s[gt..].find(&format!("</{name}>"))? + gt;
    Some(s[gt..end].trim())
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Parse the license text and the `cmdline-tools;latest` archive for `host`.
pub fn parse_manifest(xml: &str, host: &str) -> io::Result<Manifest> {
    let lic_start = format!("<license id=\"{LICENSE_ID}\"");
    let lic = xml
        .find(&lic_start)
        .ok_or_else(|| err("マニフェストにライセンスがありません"))?;
    let license_text =
        unescape(tag(&xml[lic..], "license").ok_or_else(|| err("ライセンスの解析に失敗しました"))?);

    let pkg = between(
        xml,
        "<remotePackage path=\"cmdline-tools;latest\">",
        "</remotePackage>",
    )
    .ok_or_else(|| err("cmdline-tools;latest がマニフェストにありません"))?;
    let want = format!("<host-os>{host}</host-os>");
    let mut rest = pkg;
    while let Some(block) = between(rest, "<archive>", "</archive>") {
        if block.contains(&want) {
            let size = tag(block, "size")
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| err("size 不正"))?;
            let sha1 = tag(block, "checksum")
                .ok_or_else(|| err("checksum なし"))?
                .to_ascii_lowercase();
            let url = tag(block, "url").ok_or_else(|| err("url なし"))?;
            if url.contains("..") || url.contains('/') || url.contains("://") {
                return Err(err("不正なダウンロード URL"));
            }
            return Ok(Manifest {
                license_text,
                cmdline_tools: Archive {
                    url: format!("{BASE_URL}{url}"),
                    size,
                    sha1,
                },
            });
        }
        let after = rest.find("</archive>").unwrap() + "</archive>".len();
        rest = &rest[after..];
    }
    Err(err(format!("{host} 向けアーカイブが見つかりません")))
}

pub fn fetch_manifest(http: &dyn Downloader) -> io::Result<Manifest> {
    parse_manifest(&http.get_text(MANIFEST_URL)?, host_os())
}

fn sha1_file(path: &Path) -> io::Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha1::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Extract the zip, dropping the leading `cmdline-tools/` component, into `dest`.
fn extract_strip_first(zip_path: &Path, dest: &Path) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(fs::File::open(zip_path)?)
        .map_err(|e| err(format!("zip 展開失敗: {e}")))?;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| err(format!("zip 展開失敗: {e}")))?;
        let rel = entry
            .enclosed_name()
            .ok_or_else(|| err(format!("不正なパスを含むアーカイブです: {}", entry.name())))?;
        if rel.components().any(|c| match c {
            std::path::Component::Normal(part) => {
                let name = part.to_string_lossy();
                name.contains([':', '\\']) || name.ends_with(['.', ' '])
            }
            _ => true,
        }) {
            return Err(err("不正な ZIP パスです"));
        }
        let mut comps = rel.components();
        comps.next();
        let rel: PathBuf = comps.collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let out = dest.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(p) = out.parent() {
            fs::create_dir_all(p)?;
        }
        let mut f = fs::File::create(&out)?;
        io::copy(&mut entry, &mut f)?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&out, fs::Permissions::from_mode(mode & 0o777))?;
        }
    }
    Ok(())
}

fn replace_install(staging: &Path, dest: &Path, work: tempfile::TempDir) -> io::Result<()> {
    if !staging.is_dir() {
        return Err(err("展開したディレクトリがありません"));
    }
    let backup = work.path().join("previous");
    let had_previous = match fs::rename(dest, &backup) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    if let Err(e) = fs::rename(staging, dest) {
        if had_previous {
            if let Err(restore) = fs::rename(&backup, dest) {
                let _ = work.keep();
                return Err(err(format!(
                    "更新失敗: {e}; 復元失敗: {restore}; バックアップ: {}",
                    backup.display()
                )));
            }
        }
        return Err(e);
    }
    Ok(())
}

pub struct SdkInstaller<'a> {
    pub http: &'a dyn Downloader,
    pub runner: &'a dyn CommandRunner,
    pub root: PathBuf,
    /// Upper bound for the SDK folder plus `also_counted` in bytes (`None` = unlimited).
    pub size_limit: Option<u64>,
    /// Other folders that count toward `size_limit` (the AVD folder).
    pub also_counted: Vec<PathBuf>,
}

impl SdkInstaller<'_> {
    fn counted(&self) -> Vec<&Path> {
        std::iter::once(self.root.as_path())
            .chain(self.also_counted.iter().map(PathBuf::as_path))
            .collect()
    }
}

/// Run sdkmanager with streamed output, stopping it once the install would
/// push the `counted` folders past `limit`.
pub fn run_sdkmanager_limited(
    runner: &dyn CommandRunner,
    tool: &Path,
    counted: &[&Path],
    args: &[String],
    limit: Option<u64>,
    reserve: u64,
    on_line: &mut dyn FnMut(&str),
) -> io::Result<()> {
    let mut budget = SizeBudget::start_reserving(counted, limit, reserve)?;
    let result = runner.run_streaming_until(tool, args, &mut |l| {
        on_line(l);
        budget.as_mut().is_none_or(|b| b.observe(l))
    });
    match result {
        Ok(0) => Ok(()),
        Ok(code) => Err(err(format!(
            "sdkmanager が終了コード {code} で失敗しました"
        ))),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => match &budget {
            Some(b) => Err(b.exceeded(b.needed())),
            None => Err(e),
        },
        Err(e) => Err(e),
    }
}

impl SdkInstaller<'_> {
    fn sdkmanager(&self) -> PathBuf {
        let name = if cfg!(windows) {
            "sdkmanager.bat"
        } else {
            "sdkmanager"
        };
        self.root
            .join("cmdline-tools")
            .join("latest")
            .join("bin")
            .join(name)
    }

    /// Download, verify (SHA-1) and extract the command-line tools.
    pub fn install_cmdline_tools(
        &self,
        m: &Manifest,
        on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        // The archive and its unpacked copy (roughly twice the archive) exist together.
        if let Some(b) = SizeBudget::start(&self.counted(), self.size_limit)? {
            b.check(m.cmdline_tools.size.saturating_mul(3))?;
        }
        let tmp = tempfile::tempdir_in(&self.root)?;
        let zip_path = tmp.path().join("commandlinetools.zip");
        self.http.download(
            &m.cmdline_tools.url,
            &zip_path,
            m.cmdline_tools.size,
            on_progress,
        )?;
        let actual = sha1_file(&zip_path)?;
        if actual != m.cmdline_tools.sha1 {
            return Err(err(format!(
                "チェックサム不一致（期待 {} / 実際 {actual}）",
                m.cmdline_tools.sha1
            )));
        }
        let staging = tmp.path().join("staging");
        extract_strip_first(&zip_path, &staging)?;
        let latest = self.root.join("cmdline-tools").join("latest");
        fs::create_dir_all(self.root.join("cmdline-tools"))?;
        replace_install(&staging, &latest, tmp)
    }

    /// Run `sdkmanager --licenses`, answering "y". Call only after the user
    /// has accepted the license text shown in the UI. Returns sdkmanager output.
    pub fn accept_licenses(&self) -> io::Result<String> {
        let args = vec![
            format!("--sdk_root={}", self.root.display()),
            "--licenses".to_string(),
        ];
        let out = self
            .runner
            .run_with_input(&self.sdkmanager(), &args, &"y\n".repeat(30))?;
        if out.success() {
            Ok(out.stdout)
        } else {
            Err(err(format!(
                "ライセンス処理に失敗: {}",
                out.stderr.trim().lines().last().unwrap_or("")
            )))
        }
    }

    pub fn install_packages(
        &self,
        packages: &[&str],
        on_line: &mut dyn FnMut(&str),
    ) -> io::Result<()> {
        let mut args = vec![format!("--sdk_root={}", self.root.display())];
        args.extend(packages.iter().map(|p| p.to_string()));
        run_sdkmanager_limited(
            self.runner,
            &self.sdkmanager(),
            &self.counted(),
            &args,
            self.size_limit,
            0,
            on_line,
        )
    }
}

/// Temurin (OpenJDK) package to install locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JdkPackage {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

pub const JDK_VERSION: u32 = 17;
pub const JDK_NOTICE: &str = "Eclipse Temurin (OpenJDK) 17 — GPLv2 with Classpath Exception。\nhttps://adoptium.net/ から取得し、SHA-256 を検証してから展開します。";

pub fn jdk_api_url(os: &str, arch: &str) -> String {
    format!(
        "https://api.adoptium.net/v3/assets/latest/{JDK_VERSION}/hotspot?architecture={arch}&image_type=jdk&os={os}&vendor=eclipse"
    )
}

/// (os, arch) names used by the Adoptium API for the running platform.
pub fn jdk_platform() -> io::Result<(&'static str, &'static str)> {
    let os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        return Err(err("この OS では JDK の自動インストールに対応していません"));
    };
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        return Err(err(
            "このアーキテクチャでは JDK の自動インストールに対応していません",
        ));
    };
    Ok((os, arch))
}

pub fn parse_jdk_assets(json: &str) -> io::Result<JdkPackage> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| err(format!("JDK 情報の解析に失敗: {e}")))?;
    let pkg = v
        .get(0)
        .and_then(|a| a.get("binary"))
        .and_then(|b| b.get("package"))
        .ok_or_else(|| err("JDK パッケージが見つかりません"))?;
    let s = |k: &str| pkg.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let (name, url, sha256) = (
        s("name").ok_or_else(|| err("name なし"))?,
        s("link").ok_or_else(|| err("link なし"))?,
        s("checksum")
            .ok_or_else(|| err("checksum なし"))?
            .to_ascii_lowercase(),
    );
    if !url.starts_with("https://github.com/adoptium/") {
        return Err(err("想定外の JDK ダウンロード先です"));
    }
    if !(name.ends_with(".zip") || name.ends_with(".tar.gz")) {
        return Err(err("未対応の JDK アーカイブ形式です"));
    }
    Ok(JdkPackage {
        name,
        url,
        sha256,
        size: pkg.get("size").and_then(|x| x.as_u64()).unwrap_or(0),
    })
}

pub fn fetch_jdk(http: &dyn Downloader) -> io::Result<JdkPackage> {
    let (os, arch) = jdk_platform()?;
    parse_jdk_assets(&http.get_text(&jdk_api_url(os, arch))?)
}

fn sha256_file(path: &Path) -> io::Result<String> {
    sha256_reader(&mut fs::File::open(path)?)
}

fn sha256_reader(f: &mut dyn Read) -> io::Result<String> {
    use sha2::Sha256;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Archive path without its top-level directory; `None` for the top level
/// itself. Fails on anything but plain names (`..`, roots, prefixes).
fn tar_rel(path: &Path) -> io::Result<Option<PathBuf>> {
    if path.components().any(|c| {
        !matches!(
            c,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )
    }) {
        return Err(err(format!(
            "不正なパスを含むアーカイブです: {}",
            path.display()
        )));
    }
    let rel: PathBuf = path
        .components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .skip(1)
        .collect();
    Ok((!rel.as_os_str().is_empty()).then_some(rel))
}

/// Where a symlink stored at `link` (relative to the extraction root) points,
/// worked out from the names alone; `None` if it leaves the root.
fn resolve_link_lexically(link: &Path, target: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let mut out: Vec<&std::ffi::OsStr> = link
        .parent()
        .into_iter()
        .flat_map(|p| p.components())
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n),
            _ => None,
        })
        .collect();
    for c in target.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop()?;
            }
            Component::Normal(n) => out.push(n),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out.iter().collect())
}

/// Validate every entry before anything is written: paths, entry types and
/// link targets. Returns nothing; an unsafe archive fails here as a whole.
fn check_tar_gz(archive: &Path) -> io::Result<()> {
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(fs::File::open(archive)?));
    for entry in ar.entries()? {
        let entry = entry?;
        let Some(rel) = tar_rel(&entry.path()?)? else {
            continue;
        };
        let kind = entry.header().entry_type();
        if kind == tar::EntryType::Link || kind.is_symlink() {
            if !cfg!(unix) && kind.is_symlink() {
                return Err(err("この OS ではシンボリックリンクを展開できません"));
            }
            let target = entry
                .link_name()?
                .ok_or_else(|| err("リンク先がありません"))?
                .into_owned();
            let ok = if kind == tar::EntryType::Link {
                // Hard-link targets are archive paths, top-level directory included.
                matches!(tar_rel(&target), Ok(Some(_)))
            } else {
                resolve_link_lexically(&rel, &target).is_some()
            };
            if !ok {
                return Err(err(format!(
                    "展開先の外を指すリンクです: {} -> {}",
                    rel.display(),
                    target.display()
                )));
            }
        } else if !kind.is_file() && !kind.is_dir() {
            return Err(err("未対応の tar エントリ形式です"));
        }
    }
    Ok(())
}

fn extract_tar_gz_strip_first(archive: &Path, dest: &Path) -> io::Result<()> {
    // 1. Check the whole archive first, so nothing is written for a bad one.
    check_tar_gz(archive)?;
    fs::create_dir_all(dest)?;
    // 2. Write files, directories and hard links. Symlinks come last, so no
    //    entry can be written through a link.
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(fs::File::open(archive)?));
    #[cfg(unix)]
    let mut symlinks = Vec::new();
    for entry in ar.entries()? {
        let mut entry = entry?;
        let Some(rel) = tar_rel(&entry.path()?)? else {
            continue;
        };
        let out = dest.join(&rel);
        if let Some(p) = out.parent() {
            fs::create_dir_all(p)?;
        }
        let kind = entry.header().entry_type();
        if kind == tar::EntryType::Link {
            let target = entry
                .link_name()?
                .ok_or_else(|| err("リンク先がありません"))?
                .into_owned();
            let target = tar_rel(&target)?.ok_or_else(|| err("不正なリンク先"))?;
            let _ = fs::remove_file(&out);
            fs::hard_link(dest.join(target), &out)?;
            continue;
        }
        #[cfg(unix)]
        if kind.is_symlink() {
            let target = entry
                .link_name()?
                .ok_or_else(|| err("リンク先がありません"))?
                .into_owned();
            symlinks.push((out, target));
            continue;
        }
        entry.unpack(&out)?;
    }
    // 3. Create the links, then check where each one really leads: a chain of
    //    links can escape even when every target looks harmless on its own
    //    (`a -> .` plus `b -> a/..`). A link that leads nowhere is refused too,
    //    since it cannot be checked.
    #[cfg(unix)]
    {
        for (out, target) in &symlinks {
            std::os::unix::fs::symlink(target, out)?;
        }
        let root = dest.canonicalize()?;
        for (out, target) in &symlinks {
            let ok = out
                .canonicalize()
                .is_ok_and(|resolved| resolved.starts_with(&root));
            if !ok {
                return Err(err(format!(
                    "展開先の外を指すか、存在しない先へのリンクです: {} -> {}",
                    out.display(),
                    target.display()
                )));
            }
        }
    }
    Ok(())
}

/// Install the JDK into `jdk_dir` (e.g. `<data dir>/jdk`), replacing any previous copy.
pub fn install_jdk(
    http: &dyn Downloader,
    pkg: &JdkPackage,
    jdk_dir: &Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> io::Result<()> {
    let parent = jdk_dir
        .parent()
        .ok_or_else(|| err("インストール先が不正です"))?;
    fs::create_dir_all(parent)?;
    let tmp = tempfile::tempdir_in(parent)?;
    let archive = tmp.path().join("archive");
    let staging = tmp.path().join("staging");
    // Size as announced by the Adoptium API; a generous cap if it is missing.
    let max = if pkg.size > 0 { pkg.size } else { 1 << 30 };
    http.download(&pkg.url, &archive, max, on_progress)?;
    let actual = sha256_file(&archive)?;
    if actual != pkg.sha256 {
        return Err(err(format!(
            "JDK のチェックサム不一致（期待 {} / 実際 {actual}）",
            pkg.sha256
        )));
    }
    if pkg.name.ends_with(".zip") {
        extract_strip_first(&archive, &staging)?;
    } else {
        extract_tar_gz_strip_first(&archive, &staging)?;
    }
    replace_install(&staging, jdk_dir, tmp)
}

/// `<jdk_dir>` if it contains a usable `bin/java`.
pub fn local_java_home(jdk_dir: &Path) -> Option<PathBuf> {
    let exe = if cfg!(windows) { "java.exe" } else { "java" };
    jdk_dir
        .join("bin")
        .join(exe)
        .is_file()
        .then(|| jdk_dir.to_path_buf())
}

// ------------------------------------------------------- Visual C++ runtime

/// The installer's hash and versioned download URL come from Microsoft's winget
/// package manifests on GitHub; the installer itself from Microsoft's download
/// server. Both must agree, and the file must also carry Microsoft's signature.
pub const VCREDIST_VERSIONS_URL: &str = "https://api.github.com/repos/microsoft/winget-pkgs/contents/manifests/m/Microsoft/VCRedist/2015%2B/x64";
pub const VCREDIST_MANIFEST_BASE: &str = "https://raw.githubusercontent.com/microsoft/winget-pkgs/master/manifests/m/Microsoft/VCRedist/2015%2B/x64";
const VCREDIST_PACKAGE_ID: &str = "Microsoft.VCRedist.2015+.x64";
const VCREDIST_DOWNLOAD_HOST: &str = "https://download.visualstudio.microsoft.com/";
/// The installer is about 25 MB; anything far larger is not it.
const VCREDIST_MAX_BYTES: u64 = 100 << 20;
pub const VCREDIST_NOTICE: &str = "Microsoft Visual C++ 再頒布可能パッケージ（x64）。Android SDK の adb / emulator などが必要とします。\nMicrosoft ソフトウェア ライセンス条項が適用されます: https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist\nインストールには管理者権限（UAC の確認）が必要です。Microsoft の winget マニフェスト（GitHub）に記載された SHA-256 と署名（Microsoft）を検証してから実行します。";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcRedistPackage {
    pub version: String,
    pub url: String,
    pub sha256: String,
}

fn version_key(v: &str) -> Option<Vec<u64>> {
    v.split('.').map(|p| p.parse().ok()).collect()
}

/// Newest version directory in the GitHub contents listing.
pub fn latest_vcredist_version(json: &str) -> io::Result<String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| err(format!("バージョン一覧の解析に失敗: {e}")))?;
    v.as_array()
        .into_iter()
        .flatten()
        .filter(|e| e.get("type").and_then(|t| t.as_str()) == Some("dir"))
        .filter_map(|e| e.get("name").and_then(|n| n.as_str()))
        .filter_map(|n| version_key(n).map(|k| (k, n.to_string())))
        .max()
        .map(|(_, n)| n)
        .ok_or_else(|| err("Visual C++ ランタイムのバージョンが見つかりません"))
}

/// The x64 installer entry of a winget installer manifest.
pub fn parse_vcredist_manifest(yaml: &str, version: &str) -> io::Result<VcRedistPackage> {
    let field = |block: &str, key: &str| {
        block
            .lines()
            .map(str::trim)
            .map(|l| l.trim_start_matches("- "))
            .find_map(|l| {
                l.strip_prefix(key)
                    .map(|v| v.trim().trim_matches('\'').trim_matches('"').to_string())
            })
    };
    if field(yaml, "PackageIdentifier:").as_deref() != Some(VCREDIST_PACKAGE_ID)
        || field(yaml, "PackageVersion:").as_deref() != Some(version)
    {
        return Err(err("想定外の winget マニフェストです"));
    }
    let x64 = yaml
        .split("- Architecture:")
        .skip(1)
        .find(|b| b.lines().next().map(str::trim) == Some("x64"))
        .ok_or_else(|| err("x64 のインストーラーがマニフェストにありません"))?;
    let url = field(x64, "InstallerUrl:").ok_or_else(|| err("InstallerUrl なし"))?;
    let sha256 = field(x64, "InstallerSha256:")
        .ok_or_else(|| err("InstallerSha256 なし"))?
        .to_ascii_lowercase();
    if !url.starts_with(VCREDIST_DOWNLOAD_HOST) || url.contains("..") {
        return Err(err("想定外の Visual C++ ダウンロード先です"));
    }
    if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(err("不正な SHA-256 です"));
    }
    Ok(VcRedistPackage {
        version: version.to_string(),
        url,
        sha256,
    })
}

pub fn fetch_vcredist(http: &dyn Downloader) -> io::Result<VcRedistPackage> {
    let version = latest_vcredist_version(&http.get_text(VCREDIST_VERSIONS_URL)?)?;
    let yaml = http.get_text(&format!(
        "{VCREDIST_MANIFEST_BASE}/{version}/{VCREDIST_PACKAGE_ID}.installer.yaml"
    ))?;
    parse_vcredist_manifest(&yaml, &version)
}

/// DLLs the Android SDK's native tools load from the VC++ runtime.
const VC_DLLS: [&str; 3] = ["vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll"];

/// True if any of the VC++ runtime DLLs is absent from `system32`.
pub fn vcredist_missing(system32: &Path) -> bool {
    VC_DLLS.iter().any(|d| !system32.join(d).is_file())
}

/// Windows only: is the VC++ runtime missing on this machine?
pub fn needs_vcredist() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("windir"))
        .map(PathBuf::from);
    root.is_none_or(|r| vcredist_missing(&r.join("System32")))
}

/// Open `path` so that, while the handle lives, no other process can write,
/// delete or rename it (Windows: read sharing only). Checks made through this
/// handle then still hold when the file is executed.
fn open_locked(path: &Path) -> io::Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        o.share_mode(FILE_SHARE_READ);
    }
    o.open(path)
}

fn ps_quote(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "''"))
}

fn powershell(
    runner: &dyn CommandRunner,
    exe: &Path,
    script: &str,
) -> io::Result<crate::runner::Output> {
    let args: Vec<String> = [
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        script,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    runner.run(exe, &args)
}

/// Download the VC++ redistributable, check it against the winget SHA-256 and
/// Microsoft's signature, and install it with elevation (UAC prompt).
pub fn install_vcredist(
    http: &dyn Downloader,
    runner: &dyn CommandRunner,
    pkg: &VcRedistPackage,
    work_dir: &Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    on_status: &mut dyn FnMut(&str),
) -> io::Result<()> {
    let ps = crate::syspath::powershell()?;
    install_vcredist_with(http, runner, &ps, pkg, work_dir, on_progress, on_status)
}

fn install_vcredist_with(
    http: &dyn Downloader,
    runner: &dyn CommandRunner,
    ps: &Path,
    pkg: &VcRedistPackage,
    work_dir: &Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    on_status: &mut dyn FnMut(&str),
) -> io::Result<()> {
    fs::create_dir_all(work_dir)?;
    // A fresh, empty folder per run: removed with everything in it afterwards.
    let tmp = tempfile::tempdir_in(work_dir)?;
    let exe = tmp.path().join("VC_redist.x64.exe");
    http.download(&pkg.url, &exe, VCREDIST_MAX_BYTES, on_progress)?;
    // From here until the installer has finished, the file cannot be changed or
    // swapped, so what is hashed and verified is exactly what runs elevated.
    let mut locked = open_locked(&exe)?;
    on_status("ハッシュを検証中…");
    let actual = sha256_reader(&mut locked)?;
    if actual != pkg.sha256 {
        return Err(err(format!(
            "Visual C++ インストーラーのチェックサム不一致（期待 {} / 実際 {actual}）",
            pkg.sha256
        )));
    }
    on_status("署名を検証中…");
    let q = ps_quote(&exe);
    let verify = format!(
        "$ErrorActionPreference='Stop'; $s = Get-AuthenticodeSignature -LiteralPath {q}; if ($s.Status -ne 'Valid' -or $s.SignerCertificate.GetNameInfo('SimpleName',$false) -ne 'Microsoft Corporation') {{ [Console]::Error.WriteLine('署名の検証に失敗しました'); exit 1 }}"
    );
    let out = powershell(runner, ps, &verify)?;
    if !out.success() {
        return Err(err("Visual C++ インストーラーの署名を検証できませんでした"));
    }
    on_status("インストール中…（進捗ウィンドウが表示されます。管理者権限の確認が出た場合は許可してください。数分かかることがあります）");
    let log = work_dir.join("vcredist.log");
    // Embedded double quotes keep paths with spaces as one argument.
    let qlog = format!("'\"{}\"'", log.display().to_string().replace('\'', "''"));
    // Wait with a timeout instead of -Wait so a stuck installer cannot hang the app (10 minutes).
    let install = format!(
        "try {{ $p = Start-Process -FilePath {q} -ArgumentList '/passive','/norestart','/log',{qlog} -Verb RunAs -PassThru; if (-not $p.WaitForExit(600000)) {{ [Console]::Error.WriteLine('インストーラーが時間内に終了しませんでした'); exit 2 }}; exit $p.ExitCode }} catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}"
    );
    let out = powershell(runner, ps, &install)?;
    drop(locked);
    // Switches follow the winget package ("SilentWithProgress" = /passive) plus /norestart;
    // Chocolatey uses /quiet. /passive shows a progress window so a hidden failure is visible.
    // 0 = ok, 3010/1641 = ok (restart needed), 1638 = same or newer version already installed.
    match out.status {
        0 | 3010 | 1641 | 1638 => Ok(()),
        code => {
            let tail: Vec<String> = fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .rev()
                .take(12)
                .map(str::to_string)
                .collect();
            let tail: Vec<String> = tail.into_iter().rev().collect();
            Err(err(format!(
                "Visual C++ のインストールに失敗しました（終了コード {code}）: {}\nログ: {}\n{}",
                out.stderr.trim(),
                log.display(),
                tail.join("\n")
            )))
        }
    }
}

/// Whether a Java runtime (needed by sdkmanager/avdmanager) can be found.
pub fn java_available(java_home: Option<&Path>, path_var: Option<&std::ffi::OsStr>) -> bool {
    let exe = if cfg!(windows) { "java.exe" } else { "java" };
    if java_home.is_some_and(|h| h.join("bin").join(exe).is_file()) {
        return true;
    }
    path_var.is_some_and(|p| std::env::split_paths(p).any(|d| d.join(exe).is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Output;
    use std::sync::Mutex;

    const XML: &str = r#"<root>
  <license id="android-sdk-license" type="text">Terms &amp; Conditions
1. Accept &lt;this&gt;</license>
  <remotePackage path="cmdline-tools;latest"><archives>
    <archive><complete><size>10</size><checksum type="sha1">AAA</checksum><url>commandlinetools-linux-1_latest.zip</url></complete><host-os>linux</host-os></archive>
    <archive><complete><size>20</size><checksum type="sha1">BBB</checksum><url>commandlinetools-win-1_latest.zip</url></complete><host-os>windows</host-os></archive>
  </archives></remotePackage>
</root>"#;

    #[test]
    fn parses_manifest() {
        let m = parse_manifest(XML, "windows").unwrap();
        assert_eq!(
            m.cmdline_tools.url,
            format!("{BASE_URL}commandlinetools-win-1_latest.zip")
        );
        assert_eq!(m.cmdline_tools.size, 20);
        assert_eq!(m.cmdline_tools.sha1, "bbb");
        assert_eq!(m.license_text, "Terms & Conditions\n1. Accept <this>");
        assert!(parse_manifest(XML, "macosx").is_err());
        assert!(parse_manifest("<x/>", "linux").is_err());
    }

    #[test]
    fn rejects_suspicious_url() {
        let bad = XML.replace(
            "commandlinetools-win-1_latest.zip",
            "http://evil.example/x.zip",
        );
        assert!(parse_manifest(&bad, "windows").is_err());
    }

    struct MockHttp(Vec<u8>);
    impl Downloader for MockHttp {
        fn get_text(&self, _: &str) -> io::Result<String> {
            Ok(XML.into())
        }
        fn download(
            &self,
            _: &str,
            dest: &Path,
            max: u64,
            p: &mut dyn FnMut(u64, Option<u64>),
        ) -> io::Result<()> {
            if self.0.len() as u64 > max {
                return Err(too_large(max));
            }
            fs::write(dest, &self.0)?;
            p(self.0.len() as u64, Some(self.0.len() as u64));
            Ok(())
        }
    }

    #[derive(Default)]
    struct MockRunner(Mutex<Vec<String>>);
    impl CommandRunner for MockRunner {
        fn run_with_input(&self, p: &Path, a: &[String], input: &str) -> io::Result<Output> {
            self.0.lock().unwrap().push(format!(
                "{} {} input={}",
                p.file_name().unwrap().to_string_lossy(),
                a.join(" "),
                input.len()
            ));
            Ok(Output::default())
        }
        fn run_streaming(
            &self,
            _: &Path,
            a: &[String],
            on: &mut dyn FnMut(&str),
        ) -> io::Result<i32> {
            self.0
                .lock()
                .unwrap()
                .push(format!("stream {}", a.join(" ")));
            on("ok");
            Ok(0)
        }
        fn spawn_detached(&self, _: &Path, _: &[String], _: Option<&Path>) -> io::Result<()> {
            Ok(())
        }
    }

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            for (n, d) in entries {
                w.start_file(*n, zip::write::SimpleFileOptions::default())
                    .unwrap();
                w.write_all(d).unwrap();
            }
            w.finish().unwrap();
        }
        buf.into_inner()
    }

    fn manifest_for(data: &[u8]) -> Manifest {
        let mut h = Sha1::new();
        h.update(data);
        let sha1: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Manifest {
            license_text: String::new(),
            cmdline_tools: Archive {
                url: "u".into(),
                size: data.len() as u64,
                sha1,
            },
        }
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("devman-inst-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn installs_verifies_and_strips_prefix() {
        let root = tmp("ok");
        let zip = make_zip(&[
            ("cmdline-tools/bin/sdkmanager", b"x"),
            ("cmdline-tools/lib/a.jar", b"y"),
        ]);
        let http = MockHttp(zip.clone());
        let runner = MockRunner::default();
        let inst = SdkInstaller {
            http: &http,
            runner: &runner,
            root: root.clone(),
            size_limit: None,
            also_counted: vec![],
        };
        inst.install_cmdline_tools(&manifest_for(&zip), &mut |_, _| {})
            .unwrap();
        assert!(root.join("cmdline-tools/latest/bin/sdkmanager").is_file());
        assert!(root.join("cmdline-tools/latest/lib/a.jar").is_file());
        assert!(!root.join(".download").exists());
        inst.accept_licenses().unwrap();
        inst.install_packages(&["platform-tools", "emulator"], &mut |_| {})
            .unwrap();
        let calls = runner.0.lock().unwrap().clone();
        assert!(calls[0].contains("--licenses") && calls[0].contains("input=60"));
        assert!(calls[1].ends_with("platform-tools emulator"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checksum_mismatch_and_zip_slip_rejected() {
        let root = tmp("bad");
        let zip = make_zip(&[("cmdline-tools/a", b"x")]);
        let http = MockHttp(zip.clone());
        let runner = MockRunner::default();
        let inst = SdkInstaller {
            http: &http,
            runner: &runner,
            root: root.clone(),
            size_limit: None,
            also_counted: vec![],
        };
        let mut m = manifest_for(&zip);
        m.cmdline_tools.sha1 = "0".repeat(40);
        assert!(inst.install_cmdline_tools(&m, &mut |_, _| {}).is_err());
        assert!(!root.join("cmdline-tools/latest").exists());

        let ambiguous = make_zip(&[("cmdline-tools/../file", b"x")]);
        let archive = root.join("ambiguous.zip");
        fs::write(&archive, ambiguous).unwrap();
        assert!(extract_strip_first(&archive, &root.join("out")).is_err());

        let evil = make_zip(&[("cmdline-tools/../../evil.txt", b"x")]);
        let http = MockHttp(evil.clone());
        let inst = SdkInstaller {
            http: &http,
            runner: &runner,
            root: root.clone(),
            size_limit: None,
            also_counted: vec![],
        };
        assert!(inst
            .install_cmdline_tools(&manifest_for(&evil), &mut |_, _| {})
            .is_err());
        assert!(!root.parent().unwrap().join("evil.txt").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn download_and_folder_limits() {
        let root = tmp("limit");
        let zip = make_zip(&[("cmdline-tools/a", b"x")]);
        let http = MockHttp(zip.clone());
        let runner = MockRunner::default();
        // Announced size smaller than what the server sends.
        let mut m = manifest_for(&zip);
        m.cmdline_tools.size -= 1;
        let inst = SdkInstaller {
            http: &http,
            runner: &runner,
            root: root.clone(),
            size_limit: None,
            also_counted: vec![],
        };
        assert!(inst.install_cmdline_tools(&m, &mut |_, _| {}).is_err());
        // SDK folder limit.
        let small = SdkInstaller {
            size_limit: Some(10),
            ..inst
        };
        let e = small
            .install_cmdline_tools(&manifest_for(&zip), &mut |_, _| {})
            .unwrap_err();
        assert!(e.to_string().contains("容量の上限"));
        assert!(!root.join("cmdline-tools/latest").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sdkmanager_is_stopped_past_the_limit() {
        struct Lines(Vec<&'static str>);
        impl CommandRunner for Lines {
            fn run_with_input(&self, _: &Path, _: &[String], _: &str) -> io::Result<Output> {
                Ok(Output::default())
            }
            fn run_streaming(
                &self,
                _: &Path,
                _: &[String],
                on: &mut dyn FnMut(&str),
            ) -> io::Result<i32> {
                self.0.iter().for_each(|l| on(l));
                Ok(0)
            }
            fn spawn_detached(&self, _: &Path, _: &[String], _: Option<&Path>) -> io::Result<()> {
                Ok(())
            }
        }
        let root = tmp("sdkm");
        let r = Lines(vec![
            "x.zip [#]  1% ( 1.0 MB/ 900.0 MB) ETA: 9s",
            "Unzipping x... [#]  1% ( 1.0 MB/ 1.5 GB) ETA: -----",
        ]);
        let tool = Path::new("sdkmanager");
        let mut seen = 0;
        let gib = 1u64 << 30;
        run_sdkmanager_limited(&r, tool, &[&root], &[], Some(3 * gib), 0, &mut |_| {
            seen += 1
        })
        .unwrap();
        assert_eq!(seen, 2);
        let e =
            run_sdkmanager_limited(&r, tool, &[&root], &[], Some(gib), 0, &mut |_| {}).unwrap_err();
        assert!(e.to_string().contains("容量の上限"));
        run_sdkmanager_limited(&r, tool, &[&root], &[], None, 0, &mut |_| {}).unwrap();
        // Fits alone, but not together with the AVD that is created afterwards.
        let e =
            run_sdkmanager_limited(&r, tool, &[&root], &[], Some(3 * gib), 2 * gib, &mut |_| {})
                .unwrap_err();
        assert!(e.to_string().contains("作成する AVD 2.0 GB"), "{e}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parses_jdk_assets() {
        let j = r#"[{"binary":{"package":{"name":"OpenJDK17U-jdk_x64_windows_hotspot_17.zip","link":"https://github.com/adoptium/temurin17-binaries/releases/download/x/a.zip","checksum":"ABC","size":5}}}]"#;
        let p = parse_jdk_assets(j).unwrap();
        assert_eq!(p.sha256, "abc");
        assert_eq!(p.size, 5);
        assert!(parse_jdk_assets(&j.replace("github.com/adoptium", "evil.example")).is_err());
        assert!(parse_jdk_assets("[]").is_err());
        assert!(parse_jdk_assets(&j.replace(".zip\"", ".exe\"")).is_err());
    }

    #[test]
    fn installs_jdk_zip_and_verifies() {
        use sha2::Sha256;
        let root = tmp("jdk");
        let zip = make_zip(&[("jdk-17/bin/java", b"j"), ("jdk-17/release", b"r")]);
        let mut h = Sha256::new();
        h.update(&zip);
        let sha256: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let pkg = JdkPackage {
            name: "x.zip".into(),
            url: "u".into(),
            sha256,
            size: 0,
        };
        let http = MockHttp(zip);
        let dir = root.join("jdk");
        install_jdk(&http, &pkg, &dir, &mut |_, _| {}).unwrap();
        assert!(dir.join("bin/java").is_file());
        assert!(!root.join(".x.zip").exists());
        assert_eq!(
            local_java_home(&dir).is_some(),
            cfg!(unix) || dir.join("bin/java.exe").exists()
        );
        let bad = JdkPackage {
            sha256: "0".repeat(64),
            ..pkg
        };
        assert!(install_jdk(&http, &bad, &root.join("jdk2"), &mut |_, _| {}).is_err());
        assert!(!root.join("jdk2").exists());
        fs::remove_dir_all(root).unwrap();
    }

    /// Network check against the real endpoints: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn live_manifest_and_jdk_info() {
        let m = fetch_manifest(&UreqDownloader).unwrap();
        assert!(m.license_text.contains("License Agreement"));
        assert_eq!(m.cmdline_tools.sha1.len(), 40);
        let j = fetch_jdk(&UreqDownloader).unwrap();
        assert_eq!(j.sha256.len(), 64);
        let v = fetch_vcredist(&UreqDownloader).unwrap();
        assert!(v.url.starts_with(VCREDIST_DOWNLOAD_HOST) && v.sha256.len() == 64);
    }

    #[test]
    fn extracts_tar_gz_with_hardlink_and_rejects_traversal() {
        let root = tmp("tar");
        let data = {
            let mut b = tar::Builder::new(flate2::write::GzEncoder::new(
                Vec::new(),
                flate2::Compression::fast(),
            ));
            let mut h = tar::Header::new_gnu();
            h.set_size(1);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, "jdk-17/bin/java", &b"j"[..]).unwrap();
            let mut l = tar::Header::new_gnu();
            l.set_entry_type(tar::EntryType::Link);
            l.set_size(0);
            l.set_cksum();
            b.append_link(&mut l, "jdk-17/bin/java2", "jdk-17/bin/java")
                .unwrap();
            b.into_inner().unwrap().finish().unwrap()
        };
        let f = root.join("a.tar.gz");
        fs::write(&f, &data).unwrap();
        extract_tar_gz_strip_first(&f, &root.join("out")).unwrap();
        assert!(root.join("out/bin/java").is_file());
        assert!(root.join("out/bin/java2").is_file());

        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        h.set_cksum();
        let mut raw = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        // append_data rejects "..", so write the name into the header directly.
        h.as_old_mut().name[..12].copy_from_slice(b"x/../../evil");
        h.set_cksum();
        raw.append(&h, &b"x"[..]).unwrap();
        fs::write(&f, raw.into_inner().unwrap().finish().unwrap()).unwrap();
        assert!(extract_tar_gz_strip_first(&f, &root.join("out2")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    const VC_YAML: &str = "PackageIdentifier: Microsoft.VCRedist.2015+.x64
PackageVersion: 14.52.37029.0
InstallerType: burn
Installers:
- Architecture: x86
  InstallerUrl: https://download.visualstudio.microsoft.com/download/pr/b/X86/VC_redist.x86.exe
  InstallerSha256: 1111111111111111111111111111111111111111111111111111111111111111
- Architecture: x64
  InstallerUrl: https://download.visualstudio.microsoft.com/download/pr/a/ABC/VC_redist.x64.exe
  InstallerSha256: 9C02C9ED120F671B900E6B9471D890E3B2414117A7E53F4AE2E855466FA2B7C9
ManifestType: installer
";

    #[test]
    fn parses_winget_vcredist_info() {
        let list = r#"[{"name":"14.9.1.0","type":"dir"},{"name":"14.52.37029.0","type":"dir"},{"name":"14.44.35211.0","type":"dir"},{"name":"README","type":"file"},{"name":"x.y","type":"dir"}]"#;
        assert_eq!(latest_vcredist_version(list).unwrap(), "14.52.37029.0");
        assert!(latest_vcredist_version("[]").is_err());

        let p = parse_vcredist_manifest(VC_YAML, "14.52.37029.0").unwrap();
        assert!(p.url.ends_with("/a/ABC/VC_redist.x64.exe"));
        assert_eq!(
            p.sha256,
            "9c02c9ed120f671b900e6b9471d890e3b2414117a7e53f4ae2e855466fa2b7c9"
        );
        assert!(parse_vcredist_manifest(VC_YAML, "1.0").is_err());
        let evil = VC_YAML.replace(
            "https://download.visualstudio.microsoft.com/download/pr/a",
            "https://evil.example",
        );
        assert!(parse_vcredist_manifest(&evil, "14.52.37029.0").is_err());
        let short = VC_YAML.replace("9C02C9ED", "");
        assert!(parse_vcredist_manifest(&short, "14.52.37029.0").is_err());
        let other = VC_YAML.replace("VCRedist.2015+.x64", "Other");
        assert!(parse_vcredist_manifest(&other, "14.52.37029.0").is_err());
    }

    #[test]
    fn resolves_link_targets_by_name() {
        let r = |l: &str, t: &str| resolve_link_lexically(Path::new(l), Path::new(t));
        assert_eq!(
            r("legal/java.sql/LICENSE", "../java.base/LICENSE"),
            Some(PathBuf::from("legal/java.base/LICENSE"))
        );
        assert_eq!(r("a", "."), Some(PathBuf::new()));
        assert_eq!(r("a", ".."), None);
        assert_eq!(r("x/a", "../../b"), None);
        assert_eq!(r("a", "/etc/passwd"), None);
    }

    #[cfg(unix)]
    fn tar_with(entries: &[(&str, Option<&str>)]) -> Vec<u8> {
        let mut b = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        for (path, link) in entries {
            let mut h = tar::Header::new_gnu();
            match link {
                Some(target) => {
                    h.set_entry_type(tar::EntryType::Symlink);
                    h.set_size(0);
                    h.set_cksum();
                    b.append_link(&mut h, path, target).unwrap();
                }
                None => {
                    h.set_size(1);
                    h.set_mode(0o644);
                    h.set_cksum();
                    b.append_data(&mut h, path, &b"x"[..]).unwrap();
                }
            }
        }
        b.into_inner().unwrap().finish().unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn tar_symlinks_are_checked_before_and_after() {
        let root = tmp("tarlink");
        let f = root.join("a.tar.gz");
        let run = |entries: &[(&str, Option<&str>)], out: &str| {
            fs::write(&f, tar_with(entries)).unwrap();
            extract_tar_gz_strip_first(&f, &root.join(out))
        };
        // A link inside the tree, stored before its target, works.
        run(
            &[
                ("j/legal/java.sql/LICENSE", Some("../java.base/LICENSE")),
                ("j/legal/java.base/LICENSE", None),
            ],
            "ok",
        )
        .unwrap();
        assert!(root.join("ok/legal/java.sql/LICENSE").is_file());

        // Leaving the tree is refused before anything is written.
        assert!(run(&[("j/f", None), ("j/up", Some("../../x"))], "up").is_err());
        assert!(!root.join("up").exists());
        assert!(run(&[("j/abs", Some("/etc"))], "abs").is_err());

        // Each target looks harmless alone, together they escape.
        assert!(run(&[("j/a", Some(".")), ("j/b", Some("a/.."))], "chain").is_err());
        // A link to nothing cannot be checked and is refused.
        assert!(run(&[("j/d", Some("missing"))], "dangling").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    /// While locked, the installer cannot be changed, removed or renamed (nor
    /// its folder), but can still be run.
    #[cfg(windows)]
    #[test]
    fn locked_installer_is_immutable_but_runs() {
        let d = tempfile::tempdir().unwrap();
        let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap();
        let exe = d.path().join("sub").join("whoami.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::copy(sys.join("System32").join("whoami.exe"), &exe).unwrap();

        let lock = open_locked(&exe).unwrap();
        assert!(fs::OpenOptions::new().write(true).open(&exe).is_err());
        assert!(fs::OpenOptions::new().append(true).open(&exe).is_err());
        assert!(fs::remove_file(&exe).is_err());
        assert!(fs::rename(&exe, d.path().join("sub").join("x.exe")).is_err());
        assert!(fs::rename(d.path().join("sub"), d.path().join("moved")).is_err());
        let out = std::process::Command::new(&exe).output().unwrap();
        assert!(out.status.success());
        drop(lock);
        fs::remove_file(&exe).unwrap();
    }

    #[test]
    fn vcredist_detection_and_install() {
        let d = tmp("vc");
        assert!(vcredist_missing(&d));
        for f in VC_DLLS {
            fs::write(d.join(f), "").unwrap();
        }
        assert!(!vcredist_missing(&d));
        fs::remove_file(d.join("msvcp140.dll")).unwrap();
        assert!(vcredist_missing(&d));

        struct Ps(Mutex<Vec<String>>, i32);
        impl CommandRunner for Ps {
            fn run_with_input(&self, p: &Path, a: &[String], _: &str) -> io::Result<Output> {
                self.0.lock().unwrap().push(format!(
                    "{} {}",
                    p.display(),
                    a.last().cloned().unwrap_or_default()
                ));
                Ok(Output {
                    status: if a.last().is_some_and(|s| s.contains("Start-Process")) {
                        self.1
                    } else {
                        0
                    },
                    ..Default::default()
                })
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
        use sha2::Sha256;
        let http = MockHttp(b"exe".to_vec());
        let pkg = VcRedistPackage {
            version: "1".into(),
            url: "u".into(),
            sha256: Sha256::digest(b"exe")
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        };
        let ps = Path::new("/abs/powershell.exe");
        let install = |r: &Ps, pkg: &VcRedistPackage| {
            install_vcredist_with(
                &http,
                r,
                ps,
                pkg,
                &d.join("work"),
                &mut |_, _| {},
                &mut |_| {},
            )
        };
        let ok = Ps(Mutex::new(vec![]), 3010);
        install(&ok, &pkg).unwrap();
        let calls = ok.0.lock().unwrap().clone();
        assert!(calls.iter().all(|c| c.starts_with("/abs/powershell.exe ")));
        assert!(
            calls[0].contains("Get-AuthenticodeSignature")
                && calls[0].contains("Microsoft Corporation")
        );
        assert!(
            calls[1].contains("-Verb RunAs")
                && calls[1].contains("WaitForExit")
                && calls[1].contains("'/passive','/norestart','/log'")
        );
        // The per-run folder with the installer is gone; only the log location remains.
        assert!(fs::read_dir(d.join("work")).unwrap().next().is_none());
        let bad = Ps(Mutex::new(vec![]), 1603);
        assert!(install(&bad, &pkg).is_err());
        // A hash mismatch stops before anything is run.
        let wrong = Ps(Mutex::new(vec![]), 0);
        let other = VcRedistPackage {
            sha256: "0".repeat(64),
            ..pkg.clone()
        };
        assert!(install(&wrong, &other).is_err());
        assert!(wrong.0.lock().unwrap().is_empty());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn java_detection() {
        let d = tmp("java");
        let exe = if cfg!(windows) { "java.exe" } else { "java" };
        assert!(!java_available(Some(&d), None));
        fs::create_dir_all(d.join("bin")).unwrap();
        fs::write(d.join("bin").join(exe), "").unwrap();
        assert!(java_available(Some(&d), None));
        assert!(java_available(None, Some(d.join("bin").as_os_str())));
        fs::remove_dir_all(d).unwrap();
    }
}

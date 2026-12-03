//! In-app SDK setup: fetch Google's repository manifest, show the license,
//! download the command-line tools and install SDK packages into a local root.

use crate::runner::CommandRunner;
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
    /// Download to `dest`, reporting `(downloaded, total)` bytes.
    fn download(&self, url: &str, dest: &Path, on_progress: &mut dyn FnMut(u64, Option<u64>)) -> io::Result<()>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct UreqDownloader;

/// Resolve with the OS first; if that fails (seen in locked-down VMs where
/// `nslookup` works but `getaddrinfo` does not), query public DNS servers over UDP.
struct FallbackResolver;

impl ureq::Resolver for FallbackResolver {
    fn resolve(&self, netloc: &str) -> io::Result<Vec<std::net::SocketAddr>> {
        use std::net::ToSocketAddrs;
        let system_err = match netloc.to_socket_addrs() {
            Ok(it) => {
                let v: Vec<_> = it.collect();
                if !v.is_empty() {
                    return Ok(v);
                }
                io::Error::other("no addresses")
            }
            Err(e) => e,
        };
        let (host, port) = netloc.rsplit_once(':').ok_or_else(|| err(format!("不正なアドレス: {netloc}")))?;
        let port: u16 = port.parse().map_err(|_| err(format!("不正なポート: {netloc}")))?;
        for server in ["1.1.1.1:53", "8.8.8.8:53", "9.9.9.9:53"] {
            if let Ok(ips) = dns_lookup_a(host, server) {
                if !ips.is_empty() {
                    return Ok(ips.into_iter().map(|ip| std::net::SocketAddr::new(ip.into(), port)).collect());
                }
            }
        }
        Err(err(format!("名前解決に失敗しました: {host}（OS: {system_err}。公開 DNS への問い合わせも失敗）")))
    }
}

/// Build a DNS A-record query packet.
pub fn dns_build_query(id: u16, host: &str) -> io::Result<Vec<u8>> {
    let mut q = Vec::with_capacity(host.len() + 18);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // RD, 1 question
    for label in host.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(err(format!("不正なホスト名: {host}")));
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&[0, 1, 0, 1]); // A, IN
    Ok(q)
}

fn dns_skip_name(buf: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let len = *buf.get(i)? as usize;
        if len == 0 {
            return Some(i + 1);
        }
        if len & 0xC0 == 0xC0 {
            return Some(i + 2);
        }
        i += 1 + len;
    }
}

/// Extract IPv4 addresses from a DNS response (follows CNAME chains implicitly).
pub fn dns_parse_a(buf: &[u8], id: u16) -> io::Result<Vec<std::net::Ipv4Addr>> {
    let bad = || err("DNS 応答が不正です");
    if buf.len() < 12 || buf[0..2] != id.to_be_bytes() {
        return Err(bad());
    }
    if buf[3] & 0x0F != 0 {
        return Err(err(format!("DNS エラー (rcode {})", buf[3] & 0x0F)));
    }
    let (qd, an) = (u16::from_be_bytes([buf[4], buf[5]]), u16::from_be_bytes([buf[6], buf[7]]));
    let mut i = 12;
    for _ in 0..qd {
        i = dns_skip_name(buf, i).ok_or_else(bad)? + 4;
    }
    let mut out = Vec::new();
    for _ in 0..an {
        i = dns_skip_name(buf, i).ok_or_else(bad)?;
        let h = buf.get(i..i + 10).ok_or_else(bad)?;
        let (ty, rdlen) = (u16::from_be_bytes([h[0], h[1]]), u16::from_be_bytes([h[8], h[9]]) as usize);
        i += 10;
        let rdata = buf.get(i..i + rdlen).ok_or_else(bad)?;
        if ty == 1 && rdlen == 4 {
            out.push(std::net::Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]));
        }
        i += rdlen;
    }
    Ok(out)
}

fn dns_lookup_a(host: &str, server: &str) -> io::Result<Vec<std::net::Ipv4Addr>> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0")?;
    sock.set_read_timeout(Some(std::time::Duration::from_secs(3)))?;
    sock.connect(server)?;
    let id = (std::process::id() as u16) ^ 0x5a5a;
    sock.send(&dns_build_query(id, host)?)?;
    let mut buf = [0u8; 1500];
    let n = sock.recv(&mut buf)?;
    dns_parse_a(&buf[..n], id)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .resolver(FallbackResolver)
        .timeout_connect(std::time::Duration::from_secs(20))
        .timeout_read(std::time::Duration::from_secs(60))
        .build()
}

impl Downloader for UreqDownloader {
    fn get_text(&self, url: &str) -> io::Result<String> {
        agent().get(url).call().map_err(|e| err(format!("取得失敗: {e}")))?.into_string()
    }

    fn download(&self, url: &str, dest: &Path, on_progress: &mut dyn FnMut(u64, Option<u64>)) -> io::Result<()> {
        let resp = agent().get(url).call().map_err(|e| err(format!("ダウンロード失敗: {e}")))?;
        let total = resp.header("Content-Length").and_then(|v| v.parse::<u64>().ok());
        let mut reader = resp.into_reader();
        let mut file = fs::File::create(dest)?;
        let mut buf = vec![0u8; 64 * 1024];
        let (mut done, mut last) = (0u64, 0u64);
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            done += n as u64;
            if done - last >= 512 * 1024 {
                last = done;
                on_progress(done, total);
            }
        }
        on_progress(done, total);
        Ok(())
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
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Parse the license text and the `cmdline-tools;latest` archive for `host`.
pub fn parse_manifest(xml: &str, host: &str) -> io::Result<Manifest> {
    let lic_start = format!("<license id=\"{LICENSE_ID}\"");
    let lic = xml.find(&lic_start).ok_or_else(|| err("マニフェストにライセンスがありません"))?;
    let license_text = unescape(tag(&xml[lic..], "license").ok_or_else(|| err("ライセンスの解析に失敗しました"))?);

    let pkg = between(xml, "<remotePackage path=\"cmdline-tools;latest\">", "</remotePackage>")
        .ok_or_else(|| err("cmdline-tools;latest がマニフェストにありません"))?;
    let want = format!("<host-os>{host}</host-os>");
    let mut rest = pkg;
    while let Some(block) = between(rest, "<archive>", "</archive>") {
        if block.contains(&want) {
            let size = tag(block, "size").and_then(|v| v.parse().ok()).ok_or_else(|| err("size 不正"))?;
            let sha1 = tag(block, "checksum").ok_or_else(|| err("checksum なし"))?.to_ascii_lowercase();
            let url = tag(block, "url").ok_or_else(|| err("url なし"))?;
            if url.contains("..") || url.contains('/') || url.contains("://") {
                return Err(err("不正なダウンロード URL"));
            }
            return Ok(Manifest {
                license_text,
                cmdline_tools: Archive { url: format!("{BASE_URL}{url}"), size, sha1 },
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
    let mut zip = zip::ZipArchive::new(fs::File::open(zip_path)?).map_err(|e| err(format!("zip 展開失敗: {e}")))?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| err(format!("zip 展開失敗: {e}")))?;
        let rel = entry.enclosed_name().ok_or_else(|| err(format!("不正なパスを含むアーカイブです: {}", entry.name())))?;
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
                return Err(err(format!("更新失敗: {e}; 復元失敗: {restore}; バックアップ: {}", backup.display())));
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
}

impl SdkInstaller<'_> {
    fn sdkmanager(&self) -> PathBuf {
        let name = if cfg!(windows) { "sdkmanager.bat" } else { "sdkmanager" };
        self.root.join("cmdline-tools").join("latest").join("bin").join(name)
    }

    /// Download, verify (SHA-1) and extract the command-line tools.
    pub fn install_cmdline_tools(&self, m: &Manifest, on_progress: &mut dyn FnMut(u64, Option<u64>)) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let tmp = tempfile::tempdir_in(&self.root)?;
        let zip_path = tmp.path().join("commandlinetools.zip");
        self.http.download(&m.cmdline_tools.url, &zip_path, on_progress)?;
        let actual = sha1_file(&zip_path)?;
        if actual != m.cmdline_tools.sha1 {
            return Err(err(format!("チェックサム不一致（期待 {} / 実際 {actual}）", m.cmdline_tools.sha1)));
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
        let args = vec![format!("--sdk_root={}", self.root.display()), "--licenses".to_string()];
        let out = self.runner.run_with_input(&self.sdkmanager(), &args, &"y\n".repeat(30))?;
        if out.success() {
            Ok(out.stdout)
        } else {
            Err(err(format!("ライセンス処理に失敗: {}", out.stderr.trim().lines().last().unwrap_or(""))))
        }
    }

    pub fn install_packages(&self, packages: &[&str], on_line: &mut dyn FnMut(&str)) -> io::Result<()> {
        let mut args = vec![format!("--sdk_root={}", self.root.display())];
        args.extend(packages.iter().map(|p| p.to_string()));
        let code = self.runner.run_streaming(&self.sdkmanager(), &args, on_line)?;
        if code == 0 { Ok(()) } else { Err(err(format!("sdkmanager が終了コード {code} で失敗しました"))) }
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
    let os = if cfg!(windows) { "windows" } else if cfg!(target_os = "linux") { "linux" } else {
        return Err(err("この OS では JDK の自動インストールに対応していません"));
    };
    let arch = if cfg!(target_arch = "x86_64") { "x64" } else if cfg!(target_arch = "aarch64") { "aarch64" } else {
        return Err(err("このアーキテクチャでは JDK の自動インストールに対応していません"));
    };
    Ok((os, arch))
}

pub fn parse_jdk_assets(json: &str) -> io::Result<JdkPackage> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| err(format!("JDK 情報の解析に失敗: {e}")))?;
    let pkg = v
        .get(0)
        .and_then(|a| a.get("binary"))
        .and_then(|b| b.get("package"))
        .ok_or_else(|| err("JDK パッケージが見つかりません"))?;
    let s = |k: &str| pkg.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let (name, url, sha256) = (
        s("name").ok_or_else(|| err("name なし"))?,
        s("link").ok_or_else(|| err("link なし"))?,
        s("checksum").ok_or_else(|| err("checksum なし"))?.to_ascii_lowercase(),
    );
    if !url.starts_with("https://github.com/adoptium/") {
        return Err(err("想定外の JDK ダウンロード先です"));
    }
    if !(name.ends_with(".zip") || name.ends_with(".tar.gz")) {
        return Err(err("未対応の JDK アーカイブ形式です"));
    }
    Ok(JdkPackage { name, url, sha256, size: pkg.get("size").and_then(|x| x.as_u64()).unwrap_or(0) })
}

pub fn fetch_jdk(http: &dyn Downloader) -> io::Result<JdkPackage> {
    let (os, arch) = jdk_platform()?;
    parse_jdk_assets(&http.get_text(&jdk_api_url(os, arch))?)
}

fn sha256_file(path: &Path) -> io::Result<String> {
    use sha2::Sha256;
    let mut f = fs::File::open(path)?;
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

fn extract_tar_gz_strip_first(archive: &Path, dest: &Path) -> io::Result<()> {
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(fs::File::open(archive)?));
    #[cfg(unix)]
    let mut symlinks = Vec::new();
    for entry in ar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if path.components().any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
            return Err(err(format!("不正なパスを含むアーカイブです: {}", path.display())));
        }
        let rel: PathBuf = path.components().filter(|c| matches!(c, std::path::Component::Normal(_))).skip(1).collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let out = dest.join(rel);
        if let Some(p) = out.parent() {
            fs::create_dir_all(p)?;
        }
        if entry.header().entry_type() == tar::EntryType::Link {
            // Hard-link targets are archive paths including the top-level dir.
            let target = entry.link_name()?.ok_or_else(|| err("リンク先がありません"))?.into_owned();
            if target.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
                return Err(err(format!("不正なリンク先: {}", target.display())));
            }
            let target: PathBuf = target.components().skip(1).collect();
            let _ = fs::remove_file(&out);
            fs::hard_link(dest.join(target), &out)?;
            continue;
        }
        #[cfg(unix)]
        if entry.header().entry_type().is_symlink() {
            let target = entry.link_name()?.ok_or_else(|| err("リンク先がありません"))?.into_owned();
            if target.is_absolute() {
                return Err(err("絶対パスへのリンクです"));
            }
            symlinks.push((out, target));
            continue;
        }
        if !entry.header().entry_type().is_file() && !entry.header().entry_type().is_dir() {
            return Err(err("未対応の tar エントリ形式です"));
        }
        entry.unpack(&out)?;
    }
    // Resolve links only after extracting ordinary files into the fresh staging tree.
    #[cfg(unix)]
    for (out, target) in symlinks {
        let resolved = out.parent().unwrap().join(&target).canonicalize()?;
        if !resolved.starts_with(dest.canonicalize()?) {
            return Err(err("展開先の外へのリンクです"));
        }
        std::os::unix::fs::symlink(target, out)?;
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
    let parent = jdk_dir.parent().ok_or_else(|| err("インストール先が不正です"))?;
    fs::create_dir_all(parent)?;
    let tmp = tempfile::tempdir_in(parent)?;
    let archive = tmp.path().join("archive");
    let staging = tmp.path().join("staging");
    http.download(&pkg.url, &archive, on_progress)?;
    let actual = sha256_file(&archive)?;
    if actual != pkg.sha256 {
        return Err(err(format!("JDK のチェックサム不一致（期待 {} / 実際 {actual}）", pkg.sha256)));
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
    jdk_dir.join("bin").join(exe).is_file().then(|| jdk_dir.to_path_buf())
}

// ------------------------------------------------------- Visual C++ runtime

pub const VCREDIST_URL: &str = "https://aka.ms/vs/17/release/vc_redist.x64.exe";
pub const VCREDIST_NOTICE: &str = "Microsoft Visual C++ 再頒布可能パッケージ（x64）。Android SDK の adb / emulator などが必要とします。\nMicrosoft ソフトウェア ライセンス条項が適用されます: https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist\nインストールには管理者権限（UAC の確認）が必要です。署名（Microsoft）を検証してから実行します。";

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
    let root = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("windir")).map(PathBuf::from);
    root.is_none_or(|r| vcredist_missing(&r.join("System32")))
}

fn ps_quote(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "''"))
}

fn powershell(runner: &dyn CommandRunner, script: &str) -> io::Result<crate::runner::Output> {
    let args: Vec<String> = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script].iter().map(|s| s.to_string()).collect();
    runner.run(Path::new("powershell.exe"), &args)
}

/// Download the VC++ redistributable, verify its Microsoft signature, and
/// install it silently with elevation (UAC prompt).
pub fn install_vcredist(
    http: &dyn Downloader,
    runner: &dyn CommandRunner,
    work_dir: &Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    on_status: &mut dyn FnMut(&str),
) -> io::Result<()> {
    fs::create_dir_all(work_dir)?;
    let exe = work_dir.join("vc_redist.x64.exe");
    let result = (|| {
        http.download(VCREDIST_URL, &exe, on_progress)?;
        on_status("署名を検証中…");
        let q = ps_quote(&exe);
        let verify = format!(
            "$ErrorActionPreference='Stop'; $s = Get-AuthenticodeSignature -LiteralPath {q}; if ($s.Status -ne 'Valid' -or $s.SignerCertificate.GetNameInfo('SimpleName',$false) -ne 'Microsoft Corporation') {{ [Console]::Error.WriteLine('署名の検証に失敗しました'); exit 1 }}"
        );
        let out = powershell(runner, &verify)?;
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
        let out = powershell(runner, &install)?;
        // Switches follow the winget package ("SilentWithProgress" = /passive) plus /norestart;
        // Chocolatey uses /quiet. /passive shows a progress window so a hidden failure is visible.
        // 0 = ok, 3010/1641 = ok (restart needed), 1638 = same or newer version already installed.
        match out.status {
            0 | 3010 | 1641 | 1638 => Ok(()),
            code => {
                let tail: Vec<String> = fs::read_to_string(&log).unwrap_or_default().lines().rev().take(12).map(str::to_string).collect();
                let tail: Vec<String> = tail.into_iter().rev().collect();
                Err(err(format!(
                    "Visual C++ のインストールに失敗しました（終了コード {code}）: {}\nログ: {}\n{}",
                    out.stderr.trim(),
                    log.display(),
                    tail.join("\n")
                )))
            }
        }
    })();
    let _ = fs::remove_file(&exe);
    result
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
        assert_eq!(m.cmdline_tools.url, format!("{BASE_URL}commandlinetools-win-1_latest.zip"));
        assert_eq!(m.cmdline_tools.size, 20);
        assert_eq!(m.cmdline_tools.sha1, "bbb");
        assert_eq!(m.license_text, "Terms & Conditions\n1. Accept <this>");
        assert!(parse_manifest(XML, "macosx").is_err());
        assert!(parse_manifest("<x/>", "linux").is_err());
    }

    #[test]
    fn rejects_suspicious_url() {
        let bad = XML.replace("commandlinetools-win-1_latest.zip", "http://evil.example/x.zip");
        assert!(parse_manifest(&bad, "windows").is_err());
    }

    struct MockHttp(Vec<u8>);
    impl Downloader for MockHttp {
        fn get_text(&self, _: &str) -> io::Result<String> {
            Ok(XML.into())
        }
        fn download(&self, _: &str, dest: &Path, p: &mut dyn FnMut(u64, Option<u64>)) -> io::Result<()> {
            fs::write(dest, &self.0)?;
            p(self.0.len() as u64, Some(self.0.len() as u64));
            Ok(())
        }
    }

    #[derive(Default)]
    struct MockRunner(Mutex<Vec<String>>);
    impl CommandRunner for MockRunner {
        fn run_with_input(&self, p: &Path, a: &[String], input: &str) -> io::Result<Output> {
            self.0.lock().unwrap().push(format!("{} {} input={}", p.file_name().unwrap().to_string_lossy(), a.join(" "), input.len()));
            Ok(Output::default())
        }
        fn run_streaming(&self, _: &Path, a: &[String], on: &mut dyn FnMut(&str)) -> io::Result<i32> {
            self.0.lock().unwrap().push(format!("stream {}", a.join(" ")));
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
                w.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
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
        Manifest { license_text: String::new(), cmdline_tools: Archive { url: "u".into(), size: data.len() as u64, sha1 } }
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
        let zip = make_zip(&[("cmdline-tools/bin/sdkmanager", b"x"), ("cmdline-tools/lib/a.jar", b"y")]);
        let http = MockHttp(zip.clone());
        let runner = MockRunner::default();
        let inst = SdkInstaller { http: &http, runner: &runner, root: root.clone() };
        inst.install_cmdline_tools(&manifest_for(&zip), &mut |_, _| {}).unwrap();
        assert!(root.join("cmdline-tools/latest/bin/sdkmanager").is_file());
        assert!(root.join("cmdline-tools/latest/lib/a.jar").is_file());
        assert!(!root.join(".download").exists());
        inst.accept_licenses().unwrap();
        inst.install_packages(&["platform-tools", "emulator"], &mut |_| {}).unwrap();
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
        let inst = SdkInstaller { http: &http, runner: &runner, root: root.clone() };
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
        let inst = SdkInstaller { http: &http, runner: &runner, root: root.clone() };
        assert!(inst.install_cmdline_tools(&manifest_for(&evil), &mut |_, _| {}).is_err());
        assert!(!root.parent().unwrap().join("evil.txt").exists());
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
        let pkg = JdkPackage { name: "x.zip".into(), url: "u".into(), sha256, size: 0 };
        let http = MockHttp(zip);
        let dir = root.join("jdk");
        install_jdk(&http, &pkg, &dir, &mut |_, _| {}).unwrap();
        assert!(dir.join("bin/java").is_file());
        assert!(!root.join(".x.zip").exists());
        assert_eq!(local_java_home(&dir).is_some(), cfg!(unix) || dir.join("bin/java.exe").exists());
        let bad = JdkPackage { sha256: "0".repeat(64), ..pkg };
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
    }

    #[test]
    fn extracts_tar_gz_with_hardlink_and_rejects_traversal() {
        let root = tmp("tar");
        let data = {
            let mut b = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
            let mut h = tar::Header::new_gnu();
            h.set_size(1);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, "jdk-17/bin/java", &b"j"[..]).unwrap();
            let mut l = tar::Header::new_gnu();
            l.set_entry_type(tar::EntryType::Link);
            l.set_size(0);
            l.set_cksum();
            b.append_link(&mut l, "jdk-17/bin/java2", "jdk-17/bin/java").unwrap();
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
        let mut raw = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        // append_data rejects "..", so write the name into the header directly.
        h.as_old_mut().name[..12].copy_from_slice(b"x/../../evil");
        h.set_cksum();
        raw.append(&h, &b"x"[..]).unwrap();
        fs::write(&f, raw.into_inner().unwrap().finish().unwrap()).unwrap();
        assert!(extract_tar_gz_strip_first(&f, &root.join("out2")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore]
    fn live_udp_dns() {
        assert!(!dns_lookup_a("dl.google.com", "1.1.1.1:53").unwrap().is_empty());
    }

    #[test]
    fn dns_query_and_response_roundtrip() {
        let q = dns_build_query(0x1234, "dl.google.com").unwrap();
        assert_eq!(&q[..2], &[0x12, 0x34]);
        assert_eq!(&q[12..], b"\x02dl\x06google\x03com\x00\x00\x01\x00\x01");
        // header + question echoed + one CNAME (skipped) + one A record via name pointer
        let mut r = q.clone();
        r[2] = 0x81;
        r[3] = 0x80;
        r[7] = 2; // ancount
        r.extend_from_slice(&[0xC0, 0x0C, 0, 5, 0, 1, 0, 0, 0, 60, 0, 2, 0xC0, 0x0C]); // CNAME
        r.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 142, 250, 1, 2]);
        assert_eq!(dns_parse_a(&r, 0x1234).unwrap(), vec![std::net::Ipv4Addr::new(142, 250, 1, 2)]);
        assert!(dns_parse_a(&r, 0x9999).is_err());
        let mut nx = r.clone();
        nx[3] = 0x83;
        assert!(dns_parse_a(&nx, 0x1234).is_err());
        assert!(dns_build_query(1, "a..b").is_err());
        assert!(dns_parse_a(&r[..20], 0x1234).is_err());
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
                self.0.lock().unwrap().push(format!("{} {}", p.display(), a.last().cloned().unwrap_or_default()));
                Ok(Output { status: if a.last().is_some_and(|s| s.contains("Start-Process")) { self.1 } else { 0 }, ..Default::default() })
            }
            fn run_streaming(&self, _: &Path, _: &[String], _: &mut dyn FnMut(&str)) -> io::Result<i32> {
                Ok(0)
            }
            fn spawn_detached(&self, _: &Path, _: &[String], _: Option<&Path>) -> io::Result<()> {
                Ok(())
            }
        }
        let http = MockHttp(b"exe".to_vec());
        let ok = Ps(Mutex::new(vec![]), 3010);
        install_vcredist(&http, &ok, &d.join("work"), &mut |_, _| {}, &mut |_| {}).unwrap();
        let calls = ok.0.lock().unwrap().clone();
        assert!(calls[0].contains("Get-AuthenticodeSignature") && calls[0].contains("Microsoft Corporation"));
        assert!(calls[1].contains("-Verb RunAs") && calls[1].contains("WaitForExit") && calls[1].contains("'/passive','/norestart','/log'"));
        assert!(!d.join("work/vc_redist.x64.exe").exists());
        let bad = Ps(Mutex::new(vec![]), 1603);
        assert!(install_vcredist(&http, &bad, &d.join("work"), &mut |_, _| {}, &mut |_| {}).is_err());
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

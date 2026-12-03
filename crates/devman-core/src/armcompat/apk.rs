//! APK packages: which ABIs they need, and which APKs of a split package to
//! install on a given device.
//!
//! Supported: a single `.apk`, bundletool `.apks` sets (chosen from
//! `toc.pb`), `.xapk` and `.apkm` (chosen from the split names). Archives
//! are untrusted: only entry names are read up front, and only the chosen
//! APKs are copied out, under fixed names, within count and size limits.

use super::toc::{self, ApkKind, Dim, Targeting};
use std::collections::BTreeSet;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The device an APK is installed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSpec {
    /// Supported ABIs, preferred first (`ro.product.cpu.abilist`).
    pub abis: Vec<String>,
    pub sdk: u32,
    /// Screen density in dpi.
    pub dpi: u32,
    /// Languages, preferred first (`ja`, `en`).
    pub languages: Vec<String>,
}

impl DeviceSpec {
    /// From `getprop` values; `locale` like `ja-JP`.
    pub fn from_props(abilist: &str, sdk: &str, dpi: &str, locale: &str) -> Self {
        let lang = locale
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        Self {
            abis: abilist
                .split(',')
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
                .collect(),
            sdk: sdk.trim().parse().unwrap_or(0),
            dpi: dpi.trim().parse().unwrap_or(420),
            languages: if lang.is_empty() {
                vec!["en".into()]
            } else {
                vec![lang]
            },
        }
    }
}

#[derive(Debug)]
pub enum ApkError {
    /// Encrypted archive (e.g. some `.apkm` files).
    Encrypted,
    /// Needs OBB files under `Android/obb/` (not supported).
    Obb,
    /// The APKs for this device cannot be determined unambiguously.
    Ambiguous(String),
    /// Not a package devman can install.
    Unsupported(String),
    /// Over the entry count or size limit.
    TooLarge(String),
    Io(io::Error),
}

impl fmt::Display for ApkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encrypted => write!(f, "暗号化されたパッケージはインストールできません"),
            Self::Obb => write!(
                f,
                "OBB ファイル（Android/obb/ への配置が必要）を含むパッケージには対応していません"
            ),
            Self::Ambiguous(m) => write!(f, "インストールする APK の組を決められません: {m}"),
            Self::Unsupported(m) => write!(f, "対応していないパッケージです: {m}"),
            Self::TooLarge(m) => write!(f, "パッケージが大きすぎます: {m}"),
            Self::Io(e) => write!(f, "パッケージを読めません: {e}"),
        }
    }
}

impl std::error::Error for ApkError {}

impl From<io::Error> for ApkError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<zip::result::ZipError> for ApkError {
    fn from(e: zip::result::ZipError) -> Self {
        match e {
            zip::result::ZipError::UnsupportedArchive(m) if m.contains("assword") => {
                Self::Encrypted
            }
            zip::result::ZipError::Io(e) => Self::Io(e),
            e => Self::Unsupported(e.to_string()),
        }
    }
}

impl From<ApkError> for io::Error {
    fn from(e: ApkError) -> Self {
        match e {
            ApkError::Io(e) => e,
            e => io::Error::other(e.to_string()),
        }
    }
}

/// Limits for reading an archive.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Entries in the outer archive.
    pub max_entries: usize,
    /// APKs copied out.
    pub max_selected: usize,
    /// Bytes copied out in total (declared and actually written).
    pub max_total: u64,
    /// Size of `toc.pb` / `manifest.json` / `info.json`.
    pub max_meta: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 10_000,
            max_selected: 100,
            max_total: 4 << 30,
            max_meta: 16 << 20,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageKind {
    Apk,
    Apks,
    Xapk,
    Apkm,
}

impl PackageKind {
    pub fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "apk" => Self::Apk,
            "apks" => Self::Apks,
            "xapk" => Self::Xapk,
            "apkm" => Self::Apkm,
            _ => return None,
        })
    }
}

/// APKs ready for `adb install` / `adb install-multiple`.
#[derive(Debug)]
pub struct ApkSet {
    pub kind: PackageKind,
    /// Files to install (the original file for a single APK, otherwise copies).
    pub files: Vec<PathBuf>,
    /// Names of the chosen APKs inside the archive (for display).
    pub chosen: Vec<String>,
    /// ABIs the package has native code for; empty = no native code.
    pub abis: Vec<String>,
    /// Whether the package has native code the device can run (or none at all).
    pub abi_compatible: bool,
    /// Keeps the copied APKs until the set is dropped.
    _dir: Option<tempfile::TempDir>,
}

/// Normalize ABI spellings used in split names (`arm64_v8a` → `arm64-v8a`).
fn abi_from_qualifier(q: &str) -> Option<&'static str> {
    Some(match q {
        "armeabi" => "armeabi",
        "armeabi_v7a" | "armeabi-v7a" => "armeabi-v7a",
        "arm64_v8a" | "arm64-v8a" => "arm64-v8a",
        "x86" => "x86",
        "x86_64" => "x86_64",
        "mips" => "mips",
        "mips64" => "mips64",
        "riscv64" => "riscv64",
        _ => return None,
    })
}

fn density_from_qualifier(q: &str) -> Option<u32> {
    Some(match q {
        "nodpi" => 0,
        "ldpi" => 120,
        "mdpi" => 160,
        "tvdpi" => 213,
        "hdpi" => 240,
        "xhdpi" => 320,
        "xxhdpi" => 480,
        "xxxhdpi" => 640,
        _ => return None,
    })
}

fn language_from_qualifier(q: &str) -> Option<String> {
    let mut parts = q.split(['_', '-']);
    let lang = parts.next()?;
    let ok = (2..=3).contains(&lang.len()) && lang.chars().all(|c| c.is_ascii_lowercase());
    let rest_ok = parts
        .all(|p| !p.is_empty() && p.len() <= 8 && p.chars().all(|c| c.is_ascii_alphanumeric()));
    (ok && rest_ok).then(|| lang.to_string())
}

/// ABIs that have native libraries in one APK (`lib/<abi>/…`).
fn lib_abis<R: Read + io::Seek>(zip: &zip::ZipArchive<R>) -> BTreeSet<String> {
    zip.file_names()
        .filter_map(|n| {
            let mut it = n.split('/');
            (it.next() == Some("lib"))
                .then(|| it.next())
                .flatten()
                .filter(|abi| !abi.is_empty() && it.next().is_some_and(|f| !f.is_empty()))
                .map(str::to_string)
        })
        .collect()
}

/// ABIs of a single APK, from the names in its central directory only.
pub fn apk_abis(path: &Path) -> Result<Vec<String>, ApkError> {
    let zip = zip::ZipArchive::new(File::open(path)?)?;
    Ok(lib_abis(&zip).into_iter().collect())
}

/// Best ABI for the device among `candidates` (the device's order wins).
fn best_abi<'a>(
    candidates: impl IntoIterator<Item = &'a String> + Clone,
    device: &[String],
) -> Option<String> {
    device
        .iter()
        .find(|d| candidates.clone().into_iter().any(|c| c == *d))
        .cloned()
}

/// Density bundletool would pick: the smallest one at least as high as the
/// device's, else the highest; `nodpi` (0) only when nothing else exists.
fn best_density(candidates: &[u32], dpi: u32) -> Option<u32> {
    let real: Vec<u32> = candidates.iter().copied().filter(|&d| d > 0).collect();
    if real.is_empty() {
        return candidates.first().copied();
    }
    real.iter()
        .copied()
        .filter(|&d| d >= dpi)
        .min()
        .or_else(|| real.iter().copied().max())
}

fn best_sdk(candidates: &[u32], sdk: u32) -> Option<u32> {
    candidates.iter().copied().filter(|&m| m <= sdk).max()
}

fn union<T: Clone>(d: &Dim<T>) -> Vec<T> {
    d.value.iter().chain(&d.alternatives).cloned().collect()
}

/// Whether a targeting matches the device. Each targeted dimension must hold
/// the device's best choice among the value and its alternatives.
fn matches(t: &Targeting, spec: &DeviceSpec) -> Result<bool, ApkError> {
    if let Some(dim) = t.unsupported.first() {
        return Err(ApkError::Ambiguous(format!(
            "{dim} による分割には対応していません"
        )));
    }
    if !t.sdk.value.is_empty() {
        match best_sdk(&union(&t.sdk), spec.sdk) {
            Some(b) if t.sdk.value.contains(&b) => {}
            _ => return Ok(false),
        }
    }
    if !t.abi.value.is_empty() {
        let all = union(&t.abi);
        match best_abi(&all, &spec.abis) {
            Some(b) if t.abi.value.contains(&b) => {}
            _ => return Ok(false),
        }
    }
    if !t.multi_abi.value.is_empty() {
        // Prefer the supported set with the most ABIs, then the best-ranked one.
        let rank = |set: &Vec<String>| {
            set.iter()
                .filter_map(|a| spec.abis.iter().position(|d| d == a))
                .min()
                .unwrap_or(usize::MAX)
        };
        let best = union(&t.multi_abi)
            .into_iter()
            .filter(|set| !set.is_empty() && set.iter().all(|a| spec.abis.contains(a)))
            .max_by_key(|set| (set.len(), std::cmp::Reverse(rank(set))));
        match best {
            Some(b) if t.multi_abi.value.contains(&b) => {}
            _ => return Ok(false),
        }
    }
    if !t.density.value.is_empty() {
        match best_density(&union(&t.density), spec.dpi) {
            Some(b) if t.density.value.contains(&b) => {}
            _ => return Ok(false),
        }
    }
    Ok(t.language.value.is_empty()
        || t.language.value.iter().any(|l| {
            spec.languages
                .iter()
                .any(|d| l.split(['-', '_']).next() == Some(d))
        }))
}

/// Names of the APKs to install from a bundletool `toc.pb`, plus the ABIs
/// the package offers native code for.
fn choose_from_toc(
    variants: &[toc::Variant],
    spec: &DeviceSpec,
) -> Result<(Vec<String>, BTreeSet<String>), ApkError> {
    let mut chosen_variants = Vec::new();
    for v in variants {
        if matches(&v.targeting, spec)? {
            chosen_variants.push(v);
        }
    }
    let variant = match chosen_variants.as_slice() {
        [] => {
            return Err(ApkError::Ambiguous(
                "この端末（ABI・API・画面密度）に合うバリアントがありません".into(),
            ))
        }
        [v] => *v,
        _ => {
            return Err(ApkError::Ambiguous(format!(
                "この端末に合うバリアントが {} 個あります",
                chosen_variants.len()
            )))
        }
    };
    let mut offered = BTreeSet::new();
    let mut names = Vec::new();
    let (mut split, mut standalone) = (false, false);
    for m in &variant.modules {
        let install_time =
            m.name == "base" || m.delivery == 1 || (m.delivery == 0 && !m.on_demand_deprecated);
        if !install_time || m.conditional || m.module_type == 3 {
            continue;
        }
        if m.min_sdk.is_some_and(|s| s > spec.sdk) {
            continue;
        }
        for apk in &m.apks {
            match apk.kind {
                ApkKind::Split { .. } => split = true,
                ApkKind::Standalone => standalone = true,
                ApkKind::Other => continue,
            }
            offered.extend(union(&apk.targeting.abi));
            for set in union(&apk.targeting.multi_abi) {
                offered.extend(set);
            }
            let master = apk.kind == ApkKind::Split { master: true };
            if master || matches(&apk.targeting, spec)? {
                names.push(apk.path.clone());
            }
        }
    }
    if split && standalone {
        return Err(ApkError::Ambiguous(
            "1 つのバリアントに standalone と split の APK が混在しています".into(),
        ));
    }
    if standalone && names.len() != 1 {
        return Err(ApkError::Ambiguous(format!(
            "standalone の APK が {} 個選ばれました",
            names.len()
        )));
    }
    if names.is_empty() {
        return Err(ApkError::Ambiguous(
            "インストールする APK がありません".into(),
        ));
    }
    Ok((names, offered))
}

/// One split of an `.xapk` / `.apkm`, from its name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SplitName {
    Master { module: String },
    Abi { module: String, abi: String },
    Density { module: String, dpi: u32 },
    Language { module: String, lang: String },
}

/// `base`, `split_config.arm64_v8a`, `config.xxhdpi`, `split_feature`,
/// `feature.config.en`, ... (file stem or split id).
fn parse_split_name(stem: &str) -> Result<SplitName, ApkError> {
    let s = stem.strip_prefix("split_").unwrap_or(stem);
    let (module, qualifier) = if let Some(q) = s.strip_prefix("config.") {
        ("base", Some(q))
    } else if let Some((m, q)) = s.split_once(".config.") {
        (m, Some(q))
    } else {
        (s, None)
    };
    let module = module.to_string();
    let Some(q) = qualifier else {
        return Ok(SplitName::Master { module });
    };
    if let Some(abi) = abi_from_qualifier(q) {
        Ok(SplitName::Abi {
            module,
            abi: abi.into(),
        })
    } else if let Some(dpi) = density_from_qualifier(q) {
        Ok(SplitName::Density { module, dpi })
    } else if let Some(lang) = language_from_qualifier(q) {
        Ok(SplitName::Language { module, lang })
    } else {
        Err(ApkError::Ambiguous(format!(
            "分割名 {stem} の条件を判別できません"
        )))
    }
}

/// Choose splits by name. `entries` are (archive entry name, split name).
fn choose_by_names(
    entries: &[(String, String)],
    spec: &DeviceSpec,
) -> Result<(Vec<String>, BTreeSet<String>), ApkError> {
    let parsed: Vec<(String, SplitName)> = entries
        .iter()
        .map(|(e, n)| parse_split_name(n).map(|p| (e.clone(), p)))
        .collect::<Result<_, _>>()?;
    let modules: BTreeSet<String> = parsed
        .iter()
        .map(|(_, p)| match p {
            SplitName::Master { module }
            | SplitName::Abi { module, .. }
            | SplitName::Density { module, .. }
            | SplitName::Language { module, .. } => module.clone(),
        })
        .collect();
    if !parsed
        .iter()
        .any(|(_, p)| matches!(p, SplitName::Master { module } if module == "base"))
    {
        return Err(ApkError::Ambiguous("base APK がありません".into()));
    }
    let mut names = Vec::new();
    let mut offered = BTreeSet::new();
    for m in &modules {
        let of_module = |p: &SplitName| match p {
            SplitName::Master { module }
            | SplitName::Abi { module, .. }
            | SplitName::Density { module, .. }
            | SplitName::Language { module, .. } => module == m,
        };
        let abis: Vec<String> = parsed
            .iter()
            .filter_map(|(_, p)| match p {
                SplitName::Abi { abi, .. } if of_module(p) => Some(abi.clone()),
                _ => None,
            })
            .collect();
        offered.extend(abis.iter().cloned());
        let abi = best_abi(&abis, &spec.abis);
        let dens: Vec<u32> = parsed
            .iter()
            .filter_map(|(_, p)| match p {
                SplitName::Density { dpi, .. } if of_module(p) => Some(*dpi),
                _ => None,
            })
            .collect();
        let dpi = best_density(&dens, spec.dpi);
        let masters = parsed
            .iter()
            .filter(|(_, p)| matches!(p, SplitName::Master { .. }) && of_module(p))
            .count();
        if masters != 1 {
            return Err(ApkError::Ambiguous(format!(
                "モジュール {m} の本体 APK が {masters} 個あります"
            )));
        }
        for (entry, p) in parsed.iter().filter(|(_, p)| of_module(p)) {
            let take = match p {
                SplitName::Master { .. } => true,
                SplitName::Abi { abi: a, .. } => abi.as_deref() == Some(a.as_str()),
                SplitName::Density { dpi: d, .. } => dpi == Some(*d),
                SplitName::Language { lang, .. } => spec.languages.contains(lang),
            };
            if take {
                names.push(entry.clone());
            }
        }
    }
    Ok((names, offered))
}

/// An archive entry name that is safe to look up and report: relative, no
/// `..`, no drive letters or backslashes, no trailing dots or spaces.
fn safe_entry_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains(['\\', ':', '\0'])
        && name.split('/').all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                && !c.ends_with(['.', ' '])
                && !c.chars().any(char::is_control)
        })
}

fn read_meta<R: Read + io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    name: &str,
    limits: &Limits,
) -> Result<Option<Vec<u8>>, ApkError> {
    let f = match zip.by_name(name) {
        Ok(f) => f,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if f.size() > limits.max_meta {
        return Err(ApkError::TooLarge(format!("{name} が大きすぎます")));
    }
    let mut buf = Vec::new();
    f.take(limits.max_meta + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > limits.max_meta {
        return Err(ApkError::TooLarge(format!("{name} が大きすぎます")));
    }
    Ok(Some(buf))
}

/// Analyze `path` and copy out the APKs to install on `spec`.
pub fn prepare(path: &Path, spec: &DeviceSpec, limits: &Limits) -> Result<ApkSet, ApkError> {
    prepare_in(path, spec, limits, &std::env::temp_dir())
}

/// Like [`prepare`], copying into a new folder under `work`.
pub fn prepare_in(
    path: &Path,
    spec: &DeviceSpec,
    limits: &Limits,
    work: &Path,
) -> Result<ApkSet, ApkError> {
    let kind = PackageKind::of(path).ok_or_else(|| {
        ApkError::Unsupported("拡張子が .apk / .apks / .xapk / .apkm ではありません".into())
    })?;
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    if zip.len() > limits.max_entries {
        return Err(ApkError::TooLarge(format!(
            "エントリが {} 個あります",
            zip.len()
        )));
    }
    for i in 0..zip.len() {
        let f = zip.by_index_raw(i)?;
        if f.encrypted() {
            return Err(ApkError::Encrypted);
        }
        if kind != PackageKind::Apk && f.name().starts_with("Android/obb/") {
            return Err(ApkError::Obb);
        }
    }
    if kind == PackageKind::Apk {
        let abis: Vec<String> = lib_abis(&zip).into_iter().collect();
        return Ok(ApkSet {
            kind,
            files: vec![path.to_path_buf()],
            chosen: vec![path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()],
            abi_compatible: abis.is_empty() || abis.iter().any(|a| spec.abis.contains(a)),
            abis,
            _dir: None,
        });
    }
    let apk_entries: Vec<String> = zip
        .file_names()
        .filter(|n| n.to_ascii_lowercase().ends_with(".apk"))
        .map(str::to_string)
        .collect();
    let (names, offered) = match kind {
        PackageKind::Apks => {
            let toc = read_meta(&mut zip, "toc.pb", limits)?.ok_or_else(|| {
                ApkError::Unsupported("toc.pb（APK セットの目録）がありません".into())
            })?;
            choose_from_toc(&toc::parse(&toc)?, spec)?
        }
        PackageKind::Xapk => {
            let manifest = read_meta(&mut zip, "manifest.json", limits)?
                .ok_or_else(|| ApkError::Unsupported("manifest.json がありません".into()))?;
            let v: serde_json::Value = serde_json::from_slice(&manifest)
                .map_err(|e| ApkError::Unsupported(format!("manifest.json: {e}")))?;
            if v.get("expansions")
                .and_then(|e| e.as_array())
                .is_some_and(|a| !a.is_empty())
            {
                return Err(ApkError::Obb);
            }
            let splits: Vec<(String, String)> = match v.get("split_apks").and_then(|s| s.as_array())
            {
                Some(list) => list
                    .iter()
                    .map(|s| {
                        let file = s.get("file").and_then(|f| f.as_str()).unwrap_or_default();
                        let id = s.get("id").and_then(|f| f.as_str()).unwrap_or_default();
                        let id = if id.is_empty() {
                            file.trim_end_matches(".apk")
                        } else {
                            id
                        };
                        (file.to_string(), id.to_string())
                    })
                    .collect(),
                // Old XAPKs hold a single APK.
                None if apk_entries.len() == 1 => vec![(apk_entries[0].clone(), "base".into())],
                None => {
                    return Err(ApkError::Ambiguous(
                        "manifest.json に split_apks がありません".into(),
                    ))
                }
            };
            choose_by_names(&splits, spec)?
        }
        PackageKind::Apkm => {
            if read_meta(&mut zip, "info.json", limits)?.is_none() {
                return Err(ApkError::Unsupported("info.json がありません".into()));
            }
            let splits: Vec<(String, String)> = apk_entries
                .iter()
                .filter(|e| !e.contains('/'))
                .map(|e| (e.clone(), e.trim_end_matches(".apk").to_string()))
                .collect();
            choose_by_names(&splits, spec)?
        }
        PackageKind::Apk => unreachable!(),
    };
    if names.len() > limits.max_selected {
        return Err(ApkError::TooLarge(format!(
            "APK が {} 個選ばれました",
            names.len()
        )));
    }
    // Copy out the chosen APKs under fixed names; the temporary folder (and
    // anything written so far) is removed when an error returns early.
    let dir = tempfile::Builder::new()
        .prefix("devman-apk-")
        .tempdir_in(work)?;
    let mut files = Vec::new();
    let mut declared = 0u64;
    let mut written = 0u64;
    for (i, name) in names.iter().enumerate() {
        if !safe_entry_name(name) {
            return Err(ApkError::Unsupported(format!("不正なエントリ名: {name:?}")));
        }
        let f = zip.by_name(name).map_err(|e| match e {
            zip::result::ZipError::FileNotFound => {
                ApkError::Unsupported(format!("目録にある {name} がありません"))
            }
            e => e.into(),
        })?;
        declared = declared.saturating_add(f.size());
        if declared > limits.max_total {
            return Err(ApkError::TooLarge(format!(
                "展開後の合計サイズが上限（{} MB）を超えます",
                limits.max_total >> 20
            )));
        }
        let to = dir.path().join(format!("{i:03}.apk"));
        let mut out = File::create(&to)?;
        let mut reader = f.take(limits.max_total - written + 1);
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > limits.max_total {
                return Err(ApkError::TooLarge(format!(
                    "展開後の合計サイズが上限（{} MB）を超えます",
                    limits.max_total >> 20
                )));
            }
            out.write_all(&buf[..n])?;
        }
        files.push(to);
    }
    let mut abis = offered;
    for f in &files {
        if let Ok(z) = zip::ZipArchive::new(File::open(f)?) {
            abis.extend(lib_abis(&z));
        }
    }
    let abis: Vec<String> = abis.into_iter().collect();
    Ok(ApkSet {
        kind,
        files,
        chosen: names,
        abi_compatible: abis.is_empty() || abis.iter().any(|a| spec.abis.contains(a)),
        abis,
        _dir: Some(dir),
    })
}

#[cfg(test)]
mod tests {
    use super::super::toc::enc::*;
    use super::*;
    use zip::write::SimpleFileOptions;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("devman-apk-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for (n, b) in entries {
            w.start_file(*n, SimpleFileOptions::default()).unwrap();
            w.write_all(b).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        std::fs::write(path, zip_bytes(entries)).unwrap();
    }

    fn x86_device() -> DeviceSpec {
        DeviceSpec::from_props("x86_64,arm64-v8a", "36", "420", "ja-JP")
    }

    fn arm_device() -> DeviceSpec {
        DeviceSpec::from_props("arm64-v8a,armeabi-v7a", "34", "440", "en-US")
    }

    #[test]
    fn single_apk_abis() {
        let d = tmp("single");
        let p = d.join("app.apk");
        write_zip(
            &p,
            &[
                ("AndroidManifest.xml", b"x"),
                ("lib/arm64-v8a/libfoo.so", b"x"),
                ("lib/", b""),
                ("classes.dex", b"x"),
            ],
        );
        assert_eq!(apk_abis(&p).unwrap(), vec!["arm64-v8a"]);
        let set = prepare(&p, &x86_device(), &Limits::default()).unwrap();
        assert_eq!(set.files, vec![p.clone()]);
        assert!(
            set.abi_compatible,
            "translated x86_64 device runs arm64 code"
        );
        let none = DeviceSpec::from_props("x86_64,x86", "36", "420", "en");
        assert!(
            !prepare(&p, &none, &Limits::default())
                .unwrap()
                .abi_compatible
        );

        let plain = d.join("plain.apk");
        write_zip(&plain, &[("classes.dex", b"x")]);
        let s = prepare(&plain, &none, &Limits::default()).unwrap();
        assert!(s.abis.is_empty() && s.abi_compatible);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// `toc.pb` with two variants: standalone (sdk < 21) and split (sdk >= 21)
    /// with base + feature modules, ABI/density/language splits, an on-demand module.
    fn sample_toc() -> Vec<u8> {
        let split = |path: &str, targeting: Vec<u8>, master: bool| {
            msg(
                2,
                &cat(&[
                    msg(1, &targeting),
                    msg(2, path.as_bytes()),
                    msg(3, &if master { num(2, 1) } else { vec![] }),
                ]),
            )
        };
        let abi_t = |v: u64, alts: &[u64]| {
            let mut b = abi(1, v);
            for a in alts {
                b.extend(abi(2, *a));
            }
            msg(1, &b)
        };
        let dens_t = |v: u64, alts: &[u64]| {
            let mut b = dens(1, v);
            for a in alts {
                b.extend(dens(2, *a));
            }
            msg(4, &b)
        };
        let lang_t = |v: &str| msg(3, &msg(1, v.as_bytes()));
        let module = |name: &str, delivery: u64, apks: Vec<Vec<u8>>| {
            let mut b = msg(1, &cat(&[msg(1, name.as_bytes()), num(6, delivery)]));
            for a in apks {
                b.extend(a);
            }
            msg(2, &b)
        };
        let base = module(
            "base",
            1,
            vec![
                split("splits/base-master.apk", vec![], true),
                split("splits/base-arm64_v8a.apk", abi_t(3, &[5, 2]), false),
                split("splits/base-x86_64.apk", abi_t(5, &[3, 2]), false),
                split("splits/base-armeabi_v7a.apk", abi_t(2, &[3, 5]), false),
                split("splits/base-xhdpi.apk", dens_t(6, &[7, 8]), false),
                split("splits/base-xxhdpi.apk", dens_t(7, &[6, 8]), false),
                split("splits/base-xxxhdpi.apk", dens_t(8, &[6, 7]), false),
                split("splits/base-ja.apk", lang_t("ja"), false),
                split("splits/base-en.apk", lang_t("en"), false),
            ],
        );
        let feature = module(
            "camera",
            1,
            vec![
                split("splits/camera-master.apk", vec![], true),
                split("splits/camera-arm64_v8a.apk", abi_t(3, &[5]), false),
                split("splits/camera-x86_64.apk", abi_t(5, &[3]), false),
            ],
        );
        let on_demand = module(
            "extra",
            2,
            vec![split("splits/extra-master.apk", vec![], true)],
        );
        let split_variant = msg(
            1,
            &cat(&[
                msg(1, &msg(1, &cat(&[sdk(1, 21), sdk(2, 1)]))),
                base,
                feature,
                on_demand,
                num(3, 1),
            ]),
        );
        let standalone = msg(
            1,
            &cat(&[
                msg(1, &msg(1, &cat(&[sdk(1, 1), sdk(2, 21)]))),
                msg(
                    2,
                    &cat(&[
                        msg(1, &msg(1, b"base")),
                        msg(
                            2,
                            &cat(&[msg(2, b"standalones/standalone.apk"), msg(4, &[])]),
                        ),
                    ]),
                ),
                num(3, 0),
            ]),
        );
        cat(&[standalone, split_variant])
    }

    #[test]
    fn apks_set_chooses_per_device() {
        let d = tmp("apks");
        let p = d.join("app.apks");
        let toc = sample_toc();
        let names = [
            "splits/base-master.apk",
            "splits/base-arm64_v8a.apk",
            "splits/base-x86_64.apk",
            "splits/base-armeabi_v7a.apk",
            "splits/base-xhdpi.apk",
            "splits/base-xxhdpi.apk",
            "splits/base-xxxhdpi.apk",
            "splits/base-ja.apk",
            "splits/base-en.apk",
            "splits/camera-master.apk",
            "splits/camera-arm64_v8a.apk",
            "splits/camera-x86_64.apk",
            "splits/extra-master.apk",
            "standalones/standalone.apk",
        ];
        let inner = zip_bytes(&[("lib/x86_64/liba.so", b"x")]);
        let mut entries: Vec<(&str, &[u8])> =
            names.iter().map(|n| (*n, inner.as_slice())).collect();
        entries.push(("toc.pb", toc.as_slice()));
        write_zip(&p, &entries);

        // x86_64 guest with translation: the x86_64 splits win, 420 dpi → xxhdpi.
        let set = prepare(&p, &x86_device(), &Limits::default()).unwrap();
        assert_eq!(
            set.chosen,
            [
                "splits/base-master.apk",
                "splits/base-x86_64.apk",
                "splits/base-xxhdpi.apk",
                "splits/base-ja.apk",
                "splits/camera-master.apk",
                "splits/camera-x86_64.apk",
            ]
        );
        assert_eq!(set.files.len(), 6);
        assert!(set.files.iter().all(|f| f.is_file()));
        assert!(set.abis.contains(&"arm64-v8a".to_string()) && set.abi_compatible);
        let dir = set.files[0].parent().unwrap().to_path_buf();
        drop(set);
        assert!(!dir.exists(), "copies are removed with the set");

        // ARM device, 440 dpi, English.
        let set = prepare(&p, &arm_device(), &Limits::default()).unwrap();
        assert!(set
            .chosen
            .contains(&"splits/base-arm64_v8a.apk".to_string()));
        assert!(set
            .chosen
            .contains(&"splits/camera-arm64_v8a.apk".to_string()));
        assert!(set.chosen.contains(&"splits/base-xxhdpi.apk".to_string()));
        assert!(set.chosen.contains(&"splits/base-en.apk".to_string()));
        assert!(
            !set.chosen.iter().any(|c| c.contains("extra")),
            "on-demand module skipped"
        );

        // Old device: the standalone APK alone.
        let old = DeviceSpec::from_props("x86", "19", "240", "en");
        let set = prepare(&p, &old, &Limits::default()).unwrap();
        assert_eq!(set.chosen, ["standalones/standalone.apk"]);

        // No matching ABI split: still a set (master only), flagged incompatible.
        let riscv = DeviceSpec::from_props("riscv64", "36", "420", "en");
        let set = prepare(&p, &riscv, &Limits::default()).unwrap();
        assert!(!set.abi_compatible);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn apks_without_toc_or_with_ambiguity_is_refused() {
        let d = tmp("apks-bad");
        let p = d.join("a.apks");
        write_zip(&p, &[("splits/base-master.apk", b"x")]);
        assert!(matches!(
            prepare(&p, &x86_device(), &Limits::default()),
            Err(ApkError::Unsupported(_))
        ));
        // Two variants that both fit.
        let v = msg(
            1,
            &cat(&[
                msg(
                    2,
                    &cat(&[
                        msg(1, &msg(1, b"base")),
                        msg(2, &cat(&[msg(2, b"a.apk"), msg(3, &num(2, 1))])),
                    ]),
                ),
                num(3, 0),
            ]),
        );
        let toc = cat(&[v.clone(), v]);
        write_zip(&p, &[("toc.pb", &toc), ("a.apk", b"x")]);
        assert!(matches!(
            prepare(&p, &x86_device(), &Limits::default()),
            Err(ApkError::Ambiguous(_))
        ));
        // Texture compression splits cannot be chosen here.
        let tc = msg(
            1,
            &cat(&[
                msg(
                    2,
                    &cat(&[
                        msg(1, &msg(1, b"base")),
                        msg(
                            2,
                            &cat(&[msg(1, &msg(6, &[])), msg(2, b"a.apk"), msg(3, &[])]),
                        ),
                    ]),
                ),
                num(3, 0),
            ]),
        );
        write_zip(&p, &[("toc.pb", &tc), ("a.apk", b"x")]);
        assert!(matches!(
            prepare(&p, &x86_device(), &Limits::default()),
            Err(ApkError::Ambiguous(_))
        ));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn xapk_and_apkm_by_split_names() {
        let d = tmp("xapk");
        let x = d.join("app.xapk");
        let manifest = br#"{"package_name":"com.example","split_apks":[
            {"file":"com.example.apk","id":"base"},
            {"file":"config.arm64_v8a.apk","id":"config.arm64_v8a"},
            {"file":"config.x86_64.apk","id":"config.x86_64"},
            {"file":"config.xxhdpi.apk","id":"config.xxhdpi"},
            {"file":"config.mdpi.apk","id":"config.mdpi"},
            {"file":"config.ja.apk","id":"config.ja"},
            {"file":"config.de.apk","id":"config.de"}]}"#;
        let files = [
            "com.example.apk",
            "config.arm64_v8a.apk",
            "config.x86_64.apk",
            "config.xxhdpi.apk",
            "config.mdpi.apk",
            "config.ja.apk",
            "config.de.apk",
        ];
        let mut e: Vec<(&str, &[u8])> = files.iter().map(|f| (*f, b"x".as_slice())).collect();
        e.push(("manifest.json", manifest));
        write_zip(&x, &e);
        let set = prepare(&x, &x86_device(), &Limits::default()).unwrap();
        assert_eq!(
            set.chosen,
            [
                "com.example.apk",
                "config.x86_64.apk",
                "config.xxhdpi.apk",
                "config.ja.apk"
            ]
        );

        // OBB is refused (by manifest and by entry name).
        let obb = br#"{"split_apks":[{"file":"a.apk","id":"base"}],"expansions":[{"file":"Android/obb/x/main.obb"}]}"#;
        write_zip(&x, &[("a.apk", b"x"), ("manifest.json", obb)]);
        assert!(matches!(
            prepare(&x, &x86_device(), &Limits::default()),
            Err(ApkError::Obb)
        ));
        write_zip(
            &x,
            &[
                ("a.apk", b"x"),
                ("Android/obb/x/main.obb", b"x"),
                (
                    "manifest.json",
                    br#"{"split_apks":[{"file":"a.apk","id":"base"}]}"#,
                ),
            ],
        );
        assert!(matches!(
            prepare(&x, &x86_device(), &Limits::default()),
            Err(ApkError::Obb)
        ));

        // APKM: split_config.* names; ARM device.
        let m = d.join("app.apkm");
        write_zip(
            &m,
            &[
                ("info.json", br#"{"pname":"com.example"}"#),
                ("base.apk", b"x"),
                ("split_config.arm64_v8a.apk", b"x"),
                ("split_config.armeabi_v7a.apk", b"x"),
                ("split_config.xhdpi.apk", b"x"),
                ("split_config.en.apk", b"x"),
                ("split_feature.apk", b"x"),
                ("split_feature.config.arm64_v8a.apk", b"x"),
            ],
        );
        let set = prepare(&m, &arm_device(), &Limits::default()).unwrap();
        assert_eq!(
            set.chosen,
            [
                "base.apk",
                "split_config.arm64_v8a.apk",
                "split_config.xhdpi.apk",
                "split_config.en.apk",
                "split_feature.apk",
                "split_feature.config.arm64_v8a.apk"
            ]
        );
        // An unknown qualifier makes the set ambiguous.
        write_zip(
            &m,
            &[
                ("info.json", b"{}"),
                ("base.apk", b"x"),
                ("split_config.astc.apk", b"x"),
            ],
        );
        assert!(matches!(
            prepare(&m, &arm_device(), &Limits::default()),
            Err(ApkError::Ambiguous(_))
        ));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn encrypted_apkm_is_detected() {
        let d = tmp("enc");
        use zip::unstable::write::FileOptionsExt;
        let p = d.join("app.apkm");
        let mut w = zip::ZipWriter::new(File::create(&p).unwrap());
        w.start_file("info.json", SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"{}").unwrap();
        w.start_file(
            "base.apk",
            SimpleFileOptions::default().with_deprecated_encryption(b"pw"),
        )
        .unwrap();
        w.write_all(b"x").unwrap();
        w.finish().unwrap();
        assert!(matches!(
            prepare(&p, &x86_device(), &Limits::default()),
            Err(ApkError::Encrypted)
        ));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn limits_stop_and_leave_nothing() {
        let d = tmp("limits");
        let p = d.join("big.xapk");
        let big = vec![0u8; 64 * 1024];
        write_zip(&p, &[
            ("manifest.json", br#"{"split_apks":[{"file":"a.apk","id":"base"},{"file":"config.ja.apk","id":"config.ja"}]}"#),
            ("a.apk", &big),
            ("config.ja.apk", &big),
        ]);
        let small = Limits {
            max_total: 100 * 1024,
            ..Limits::default()
        };
        let work = d.join("work");
        std::fs::create_dir_all(&work).unwrap();
        assert!(matches!(
            prepare_in(&p, &x86_device(), &small, &work),
            Err(ApkError::TooLarge(_))
        ));
        assert_eq!(
            std::fs::read_dir(&work).unwrap().count(),
            0,
            "partial copies removed"
        );
        let few = Limits {
            max_entries: 2,
            ..Limits::default()
        };
        assert!(matches!(
            prepare(&p, &x86_device(), &few),
            Err(ApkError::TooLarge(_))
        ));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn entry_names_and_qualifiers() {
        assert!(safe_entry_name("splits/base-master.apk"));
        for bad in [
            "../x.apk",
            "/abs.apk",
            "a\\b.apk",
            "c:x.apk",
            "a/./b.apk",
            "x.apk.",
            "x.apk ",
            "",
        ] {
            assert!(!safe_entry_name(bad), "{bad}");
        }
        assert_eq!(language_from_qualifier("zh_TW").as_deref(), Some("zh"));
        assert_eq!(language_from_qualifier("astc"), None);
        assert_eq!(best_density(&[320, 480, 640], 420), Some(480));
        assert_eq!(best_density(&[160, 240], 420), Some(240));
        assert_eq!(best_density(&[0], 420), Some(0));
        assert_eq!(
            PackageKind::of(Path::new("A.APKS")),
            Some(PackageKind::Apks)
        );
        assert_eq!(PackageKind::of(Path::new("a.zip")), None);
    }
}

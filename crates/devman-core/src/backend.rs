//! Execution backends (how a virtual device runs) and the states shared by
//! every backend: ARM app support and whether the backend can be used here.

/// How a virtual device runs. The order matches the UI (`VmRow.backend`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub enum Backend {
    /// The SDK's Android Emulator running an AVD.
    #[default]
    AndroidEmulator,
    /// QEMU started directly with a guest image the user provides.
    Qemu,
    /// Android in a container (Redroid on WSL2 + Docker).
    Container,
}

impl Backend {
    pub const ALL: [Backend; 3] = [Self::AndroidEmulator, Self::Qemu, Self::Container];

    /// Short badge text shown next to each device.
    pub fn badge(self) -> &'static str {
        match self {
            Self::AndroidEmulator => "AVD",
            Self::Qemu => "QEMU",
            Self::Container => "CTR",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::AndroidEmulator => "Android Emulator",
            Self::Qemu => "QEMU 直接",
            Self::Container => "コンテナ",
        }
    }

    /// Stable key for settings files.
    pub fn key(self) -> &'static str {
        match self {
            Self::AndroidEmulator => "avd",
            Self::Qemu => "qemu",
            Self::Container => "container",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.key() == s)
    }

    pub fn index(self) -> i32 {
        self as i32
    }

    pub fn from_index(i: i32) -> Option<Self> {
        Self::ALL.get(usize::try_from(i).ok()?).copied()
    }
}

/// Whether arm64 apps can run on a device. Independent of the backend.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ArmSupport {
    /// Not enough information.
    #[default]
    Unknown,
    /// The system image is expected to translate ARM code (not checked yet).
    LikelyTranslated,
    /// Checked on the running device: arm64-v8a is declared, a native bridge
    /// is configured and its library exists.
    Translated { bridge: String },
    /// The guest is arm64 itself (no translation; slow on an x86_64 host).
    NativeArm,
    /// No arm64 support (AOSP image, API 29 or older, 32-bit x86, ...).
    None,
}

impl ArmSupport {
    /// Code used by the UI (`VmRow.arm`): 0 unknown, 1 likely, 2 translated,
    /// 3 native, 4 none.
    pub fn code(&self) -> i32 {
        match self {
            Self::Unknown => 0,
            Self::LikelyTranslated => 1,
            Self::Translated { .. } => 2,
            Self::NativeArm => 3,
            Self::None => 4,
        }
    }

    /// Badge text; empty when no badge is shown.
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Unknown => "",
            Self::LikelyTranslated => "ARM64 ? 未確認",
            Self::Translated { .. } => "ARM64 ✓ 変換",
            Self::NativeArm => "ARM64 ネイティブ・低速",
            Self::None => "ARM64 ✕",
        }
    }

    /// One-line explanation for details and tooltips.
    pub fn describe(&self) -> String {
        match self {
            Self::Unknown => "不明（判定に必要な情報がありません）".into(),
            Self::LikelyTranslated => {
                "変換の候補（起動すると変換設定を確認します。アプリの動作は実際に試してください）"
                    .into()
            }
            Self::Translated { bridge } => format!("変換設定を確認済み（{bridge}）"),
            Self::NativeArm => "arm64 のゲスト（変換なし。x86_64 のホストでは低速）".into(),
            Self::None => "arm64 アプリは動きません（AOSP・API 29 以下・32 ビットなど）".into(),
        }
    }

    pub fn runs_arm64(&self) -> bool {
        matches!(
            self,
            Self::LikelyTranslated | Self::Translated { .. } | Self::NativeArm
        )
    }
}

/// Whether a backend can be used on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Ready,
    /// Usable after the listed steps (shown to the user; never done automatically).
    NeedsSetup(Vec<String>),
    /// Cannot be used on this host, with the reason.
    Unsupported(String),
}

impl Availability {
    /// UI code: 0 ready, 1 needs setup, 2 unsupported.
    pub fn code(&self) -> i32 {
        match self {
            Self::Ready => 0,
            Self::NeedsSetup(_) => 1,
            Self::Unsupported(_) => 2,
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    pub fn text(&self) -> String {
        match self {
            Self::Ready => "✓ 使用可".into(),
            Self::NeedsSetup(v) => format!("⚠ 要設定: {}", v.join(" / ")),
            Self::Unsupported(r) => format!("✕ 使用不可: {r}"),
        }
    }
}

/// Identifies one device across backends: names are unique only within a backend.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VmKey {
    pub backend: Backend,
    pub name: String,
}

impl VmKey {
    pub fn new(backend: Backend, name: impl Into<String>) -> Self {
        Self {
            backend,
            name: name.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_codes_round_trip() {
        for b in Backend::ALL {
            assert_eq!(Backend::from_index(b.index()), Some(b));
            assert_eq!(Backend::from_key(b.key()), Some(b));
        }
        assert_eq!(Backend::from_index(3), None);
        assert_eq!(Backend::from_index(-1), None);
        assert_eq!(Backend::from_key("x"), None);
        assert_eq!(Backend::Container.badge(), "CTR");
    }

    #[test]
    fn arm_support_codes_and_badges() {
        let t = ArmSupport::Translated {
            bridge: "libndk_translation.so".into(),
        };
        assert_eq!(t.code(), 2);
        assert!(t.describe().contains("libndk_translation.so"));
        assert_eq!(ArmSupport::Unknown.badge(), "");
        assert!(ArmSupport::LikelyTranslated.runs_arm64());
        assert!(!ArmSupport::None.runs_arm64());
        assert_eq!(
            Availability::NeedsSetup(vec!["a".into(), "b".into()]).text(),
            "⚠ 要設定: a / b"
        );
    }
}

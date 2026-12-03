//! Can a device run arm64 apps? Estimates from the system image, the check on
//! a running device, and the ABIs an APK needs.

pub mod apk;
mod toc;

use crate::avd::FormFactor;
use crate::backend::ArmSupport;
use crate::bridge::SystemImage;

pub use apk::{apk_abis, ApkError, ApkSet, DeviceSpec};

/// Leading integer of an API string: `36` → 36, `36.1` → 36. Codenames and
/// previews (`UpsideDownCake`, `canary-…`) → `None`.
pub fn api_major(api: &str) -> Option<u32> {
    let digits: String = api.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = &api[digits.len()..];
    // `36.1` is a minor release; `36-ext` and the like are not plain numbers.
    if !(rest.is_empty() || rest.starts_with('.') && rest[1..].chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    digits.parse().ok()
}

/// Google APIs / Google Play images and their variants (`_ps16k`, ...).
fn google_tag(tag: &str) -> bool {
    tag.starts_with("google_apis")
}

/// 16 KB page size images (`google_apis_ps16k`, `google_apis_playstore_ps16k`).
pub fn is_ps16k(tag: &str) -> bool {
    tag.contains("ps16k")
}

/// ARM support of an image (or of an AVD made from it) on an x86_64 host,
/// from its ABI, tag and API alone.
pub fn arm_support_for(abi: &str, tag: &str, api: &str) -> ArmSupport {
    match abi {
        "arm64-v8a" => return ArmSupport::NativeArm,
        "x86" | "armeabi-v7a" => return ArmSupport::None,
        _ => {}
    }
    if tag == "default" {
        return ArmSupport::None;
    }
    if abi != "x86_64" || !google_tag(tag) {
        return ArmSupport::Unknown;
    }
    match api_major(api) {
        Some(n) if n >= 30 => ArmSupport::LikelyTranslated,
        Some(_) => ArmSupport::None,
        None => ArmSupport::Unknown,
    }
}

pub fn image_arm_support(image: &SystemImage) -> ArmSupport {
    arm_support_for(&image.abi, &image.tag, &image.api)
}

/// An arm64 image that the x86_64 emulator refuses to start (API 28 and newer).
pub fn arm64_unbootable_on_x86(image: &SystemImage, host_abi: &str) -> bool {
    host_abi == "x86_64"
        && image.abi == "arm64-v8a"
        && api_major(&image.api).is_none_or(|n| n >= 28)
}

/// Images for the "ARM アプリ対応" tab: every image expected to translate ARM
/// code that suits `form`, newest API first, Google Play before Google APIs
/// within an API level, 16 KB page size images last.
pub fn arm_images(images: &[SystemImage], form: FormFactor) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..images.len())
        .filter(|&i| {
            images[i].suits(form) && image_arm_support(&images[i]) == ArmSupport::LikelyTranslated
        })
        .collect();
    idx.sort_by_key(|&i| {
        let im = &images[i];
        (
            is_ps16k(&im.tag),
            std::cmp::Reverse(im.api_sort_key()),
            !im.tag.contains("playstore"),
            im.tag.clone(),
        )
    });
    idx
}

/// Short text for the image list's ARM column.
pub fn arm_column(support: &ArmSupport) -> &'static str {
    match support {
        ArmSupport::LikelyTranslated => "? arm64 変換の候補",
        ArmSupport::Translated { .. } => "✓ 変換",
        ArmSupport::NativeArm => "arm64",
        ArmSupport::None => "– 非対応",
        ArmSupport::Unknown => "? 不明",
    }
}

/// Note for an image row, if any.
pub fn image_note(image: &SystemImage, host_abi: &str) -> &'static str {
    if arm64_unbootable_on_x86(image, host_abi) {
        "このホストでは起動不可"
    } else if is_ps16k(&image.tag) && image_arm_support(image).runs_arm64() {
        "16KB ページ（変換との相性は未検証）"
    } else {
        ""
    }
}

/// A native bridge library name as found in `ro.dalvik.vm.native.bridge`:
/// a plain file name only (the property comes from the guest).
pub fn valid_bridge_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.ends_with(".so")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && !name.starts_with('.')
}

/// What a running device reports about ARM support.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArmProbe {
    /// `ro.product.cpu.abilist`
    pub abilist: String,
    /// `ro.dalvik.vm.native.bridge` (`0` or empty when none)
    pub native_bridge: String,
    /// Whether `/system/lib64/<native_bridge>` exists; `None` when it could
    /// not be checked (connection error, permission, ...).
    pub bridge_exists: Option<bool>,
}

/// Decide ARM support from a running device. Pure, for testing.
///
/// `abilist` alone is not trusted: an image can declare arm64-v8a without
/// shipping any translator.
pub fn runtime_arm_support(
    abilist: &str,
    native_bridge: &str,
    bridge_exists: Option<bool>,
) -> ArmSupport {
    let abis: Vec<&str> = abilist
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .collect();
    if abis.is_empty() {
        return ArmSupport::Unknown;
    }
    let bridge = native_bridge.trim();
    let has_bridge = !bridge.is_empty() && bridge != "0";
    if abis[0] == "arm64-v8a" && !has_bridge {
        return ArmSupport::NativeArm;
    }
    if !abis.contains(&"arm64-v8a") || !has_bridge {
        return ArmSupport::None;
    }
    if !valid_bridge_name(bridge) {
        return ArmSupport::None;
    }
    match bridge_exists {
        Some(true) => ArmSupport::Translated {
            bridge: bridge.to_string(),
        },
        Some(false) => ArmSupport::None,
        None => ArmSupport::Unknown,
    }
}

impl ArmProbe {
    pub fn support(&self) -> ArmSupport {
        runtime_arm_support(&self.abilist, &self.native_bridge, self.bridge_exists)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(api: &str, tag: &str, abi: &str) -> SystemImage {
        SystemImage {
            package: format!("system-images;android-{api};{tag};{abi}"),
            api: api.into(),
            tag: tag.into(),
            abi: abi.into(),
            description: String::new(),
            installed: false,
        }
    }

    #[test]
    fn api_major_cases() {
        assert_eq!(api_major("36"), Some(36));
        assert_eq!(api_major("36.1"), Some(36));
        assert_eq!(api_major("UpsideDownCake"), None);
        assert_eq!(api_major("canary-20261104"), None);
        assert_eq!(api_major("36-ext15"), None);
        assert_eq!(api_major(""), None);
    }

    #[test]
    fn image_estimates() {
        let s = |api, tag, abi| image_arm_support(&img(api, tag, abi));
        assert_eq!(
            s("36", "google_apis_playstore", "x86_64"),
            ArmSupport::LikelyTranslated
        );
        assert_eq!(
            s("36.1", "google_apis", "x86_64"),
            ArmSupport::LikelyTranslated
        );
        assert_eq!(
            s("37", "google_apis_playstore_ps16k", "x86_64"),
            ArmSupport::LikelyTranslated
        );
        assert_eq!(
            s("30", "google_apis", "x86_64"),
            ArmSupport::LikelyTranslated
        );
        assert_eq!(s("29", "google_apis", "x86_64"), ArmSupport::None);
        assert_eq!(s("36", "default", "x86_64"), ArmSupport::None);
        assert_eq!(s("36", "google_apis", "x86"), ArmSupport::None);
        assert_eq!(s("Baklava", "google_apis", "x86_64"), ArmSupport::Unknown);
        assert_eq!(s("35", "android-tv", "x86_64"), ArmSupport::Unknown);
        assert_eq!(s("35", "google_apis", "arm64-v8a"), ArmSupport::NativeArm);
        assert!(arm64_unbootable_on_x86(
            &img("35", "google_apis", "arm64-v8a"),
            "x86_64"
        ));
        assert!(!arm64_unbootable_on_x86(
            &img("27", "google_apis", "arm64-v8a"),
            "x86_64"
        ));
        assert!(!arm64_unbootable_on_x86(
            &img("35", "google_apis", "arm64-v8a"),
            "arm64-v8a"
        ));
    }

    #[test]
    fn arm_tab_order() {
        let imgs = vec![
            img("36", "google_apis", "x86_64"),
            img("37", "google_apis_playstore_ps16k", "x86_64"),
            img("36", "google_apis_playstore", "x86_64"),
            img("36", "default", "x86_64"),
            img("36", "google_apis", "arm64-v8a"),
            img("35", "google_apis_playstore", "x86_64"),
            img("29", "google_apis_playstore", "x86_64"),
            img("35", "android-tv", "x86_64"),
        ];
        let tags: Vec<String> = arm_images(&imgs, FormFactor::Phone)
            .into_iter()
            .map(|i| format!("{}/{}", imgs[i].api, imgs[i].tag))
            .collect();
        assert_eq!(
            tags,
            [
                "36/google_apis_playstore",
                "36/google_apis",
                "35/google_apis_playstore",
                "37/google_apis_playstore_ps16k",
            ]
        );
        assert!(arm_images(&imgs, FormFactor::Tv).is_empty());
        assert_eq!(
            image_note(&imgs[1], "x86_64"),
            "16KB ページ（変換との相性は未検証）"
        );
        assert_eq!(image_note(&imgs[4], "x86_64"), "このホストでは起動不可");
        assert_eq!(image_note(&imgs[0], "x86_64"), "");
    }

    #[test]
    fn runtime_decision() {
        let r = runtime_arm_support;
        let abis = "x86_64,arm64-v8a";
        assert_eq!(
            r(abis, "libndk_translation.so", Some(true)),
            ArmSupport::Translated {
                bridge: "libndk_translation.so".into()
            }
        );
        assert_eq!(
            r(abis, "libhoudini.so", Some(true)),
            ArmSupport::Translated {
                bridge: "libhoudini.so".into()
            }
        );
        // Declared, but the library is missing (e.g. a container image).
        assert_eq!(
            r(abis, "libndk_translation.so", Some(false)),
            ArmSupport::None
        );
        // Could not check: ask again later.
        assert_eq!(r(abis, "libndk_translation.so", None), ArmSupport::Unknown);
        assert_eq!(r(abis, "0", Some(true)), ArmSupport::None);
        assert_eq!(r(abis, "", None), ArmSupport::None);
        assert_eq!(
            r("x86_64,x86", "libndk_translation.so", Some(true)),
            ArmSupport::None
        );
        assert_eq!(r("arm64-v8a,armeabi-v7a", "0", None), ArmSupport::NativeArm);
        assert_eq!(r("", "", None), ArmSupport::Unknown);
        // A path or odd name from the guest is not accepted.
        assert_eq!(r(abis, "../../evil.so", Some(true)), ArmSupport::None);
        assert_eq!(r(abis, "lib/x.so", Some(true)), ArmSupport::None);
        assert!(!valid_bridge_name(".so"));
    }
}

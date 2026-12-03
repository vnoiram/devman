//! Tiny tab-separated on-disk cache for the (slow to fetch) device definition
//! and system image lists, so the wizard can show them instantly.

use crate::bridge::{DeviceDefinition, SystemImage};
use std::{fs, io, path::Path};

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

pub fn save_images(dir: &Path, images: &[SystemImage]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let text: String = images
        .iter()
        .map(|i| {
            format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                clean(&i.package),
                clean(&i.api),
                clean(&i.tag),
                clean(&i.abi),
                clean(&i.description),
                i.installed as u8
            )
        })
        .collect();
    fs::write(dir.join("images-v2.tsv"), text)
}

pub fn load_images(dir: &Path) -> Vec<SystemImage> {
    let Ok(text) = fs::read_to_string(dir.join("images-v2.tsv")) else {
        return vec![];
    };
    text.lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            (c.len() == 6).then(|| SystemImage {
                package: c[0].into(),
                api: c[1].into(),
                tag: c[2].into(),
                abi: c[3].into(),
                description: c[4].into(),
                installed: c[5] == "1",
            })
        })
        .collect()
}

pub fn save_defs(dir: &Path, defs: &[DeviceDefinition]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let text: String = defs
        .iter()
        .map(|d| {
            format!(
                "{}\t{}\t{}\t{}\n",
                clean(&d.id),
                clean(&d.name),
                clean(&d.oem),
                clean(&d.tag)
            )
        })
        .collect();
    fs::write(dir.join("defs.tsv"), text)
}

pub fn load_defs(dir: &Path) -> Vec<DeviceDefinition> {
    let Ok(text) = fs::read_to_string(dir.join("defs.tsv")) else {
        return vec![];
    };
    text.lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            (c.len() == 4).then(|| DeviceDefinition {
                id: c[0].into(),
                name: c[1].into(),
                oem: c[2].into(),
                tag: c[3].into(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("devman-cache-{}", std::process::id()));
        assert!(load_images(&dir).is_empty() && load_defs(&dir).is_empty());
        let im = vec![SystemImage {
            package: "system-images;android-34;google_apis;x86_64".into(),
            api: "34".into(),
            tag: "google_apis".into(),
            abi: "x86_64".into(),
            description: "A\tB".into(),
            installed: true,
        }];
        save_images(&dir, &im).unwrap();
        let got = load_images(&dir);
        assert_eq!(got[0].package, im[0].package);
        assert_eq!(got[0].description, "A B");
        assert!(got[0].installed);
        let d = vec![DeviceDefinition {
            id: "pixel_7".into(),
            name: "Pixel 7".into(),
            oem: "Google".into(),
            tag: String::new(),
        }];
        save_defs(&dir, &d).unwrap();
        assert_eq!(load_defs(&dir), d);
        let _ = fs::remove_dir_all(&dir);
    }
}

//! Minimal reader for bundletool's APK set table of contents (`toc.pb`,
//! a `BuildApksResult` protobuf message). Only the fields needed to choose
//! the APKs for one device are decoded; field numbers follow bundletool's
//! `commands.proto` / `targeting.proto`.

use std::io;

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("toc.pb: {msg}"))
}

enum Val<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

fn varint(buf: &[u8], pos: &mut usize) -> io::Result<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *buf.get(*pos).ok_or_else(|| bad("truncated varint"))?;
        *pos += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err(bad("varint too long"))
}

/// Every field of one message, in order.
fn fields(buf: &[u8]) -> io::Result<Vec<(u32, Val<'_>)>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let key = varint(buf, &mut pos)?;
        let no = u32::try_from(key >> 3).map_err(|_| bad("field number"))?;
        let val = match key & 7 {
            0 => Val::Varint(varint(buf, &mut pos)?),
            1 => {
                pos = pos
                    .checked_add(8)
                    .filter(|&p| p <= buf.len())
                    .ok_or_else(|| bad("truncated"))?;
                Val::Fixed
            }
            2 => {
                let len = usize::try_from(varint(buf, &mut pos)?).map_err(|_| bad("length"))?;
                let end = pos
                    .checked_add(len)
                    .filter(|&e| e <= buf.len())
                    .ok_or_else(|| bad("truncated"))?;
                let v = Val::Bytes(&buf[pos..end]);
                pos = end;
                v
            }
            5 => {
                pos = pos
                    .checked_add(4)
                    .filter(|&p| p <= buf.len())
                    .ok_or_else(|| bad("truncated"))?;
                Val::Fixed
            }
            _ => return Err(bad("unsupported wire type")),
        };
        out.push((no, val));
    }
    Ok(out)
}

fn bytes_of<'a>(v: &Val<'a>) -> io::Result<&'a [u8]> {
    match v {
        Val::Bytes(b) => Ok(b),
        _ => Err(bad("expected a message")),
    }
}

fn varint_of(v: &Val<'_>) -> io::Result<u64> {
    match v {
        Val::Varint(n) => Ok(*n),
        _ => Err(bad("expected a number")),
    }
}

/// Values a split targets and the alternatives it competes with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dim<T> {
    pub value: Vec<T>,
    pub alternatives: Vec<T>,
}

fn dim<T>(buf: &[u8], one: impl Fn(&[u8]) -> io::Result<Option<T>>) -> io::Result<Dim<T>> {
    let mut d = Dim {
        value: vec![],
        alternatives: vec![],
    };
    for (no, v) in fields(buf)? {
        let target = match no {
            1 => &mut d.value,
            2 => &mut d.alternatives,
            _ => continue,
        };
        if let Some(x) = one(bytes_of(&v)?)? {
            target.push(x);
        }
    }
    Ok(d)
}

/// `Abi.AbiAlias` → Android ABI name.
pub fn abi_name(alias: u64) -> Option<&'static str> {
    Some(match alias {
        1 => "armeabi",
        2 => "armeabi-v7a",
        3 => "arm64-v8a",
        4 => "x86",
        5 => "x86_64",
        6 => "mips",
        7 => "mips64",
        8 => "riscv64",
        _ => return None,
    })
}

fn abi(buf: &[u8]) -> io::Result<Option<String>> {
    for (no, v) in fields(buf)? {
        if no == 1 {
            return Ok(abi_name(varint_of(&v)?).map(str::to_string));
        }
    }
    Ok(None)
}

/// `ScreenDensity.DensityAlias` → dpi (`NODPI` → 0).
fn density_dpi(alias: u64) -> Option<u32> {
    Some(match alias {
        1 => 0,
        2 => 120,
        3 => 160,
        4 => 213,
        5 => 240,
        6 => 320,
        7 => 480,
        8 => 640,
        _ => return None,
    })
}

fn density(buf: &[u8]) -> io::Result<Option<u32>> {
    for (no, v) in fields(buf)? {
        match no {
            1 => return Ok(density_dpi(varint_of(&v)?)),
            2 => return Ok(u32::try_from(varint_of(&v)?).ok()),
            _ => {}
        }
    }
    Ok(None)
}

/// `SdkVersion { Int32Value min = 1 }` → min.
fn sdk_version(buf: &[u8]) -> io::Result<Option<u32>> {
    for (no, v) in fields(buf)? {
        if no == 1 {
            for (n2, v2) in fields(bytes_of(&v)?)? {
                if n2 == 1 {
                    return Ok(u32::try_from(varint_of(&v2)?).ok());
                }
            }
            return Ok(Some(0));
        }
    }
    Ok(Some(0))
}

fn string(buf: &[u8]) -> io::Result<Option<String>> {
    String::from_utf8(buf.to_vec())
        .map(Some)
        .map_err(|_| bad("invalid string"))
}

/// `MultiAbi { repeated Abi abi = 1 }` → ABI names.
fn multi_abi(buf: &[u8]) -> io::Result<Option<Vec<String>>> {
    let mut v = Vec::new();
    for (no, f) in fields(buf)? {
        if no == 1 {
            if let Some(a) = abi(bytes_of(&f)?)? {
                v.push(a);
            }
        }
    }
    Ok(Some(v))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Targeting {
    pub sdk: Dim<u32>,
    pub abi: Dim<String>,
    pub multi_abi: Dim<Vec<String>>,
    pub density: Dim<u32>,
    pub language: Dim<String>,
    /// Targeting on a dimension this reader does not choose by (texture
    /// compression, sanitizer, device tier/group, ...).
    pub unsupported: Vec<&'static str>,
}

fn variant_targeting(buf: &[u8]) -> io::Result<Targeting> {
    let mut t = Targeting::default();
    for (no, v) in fields(buf)? {
        let b = bytes_of(&v)?;
        match no {
            1 => t.sdk = dim(b, sdk_version)?,
            2 => t.abi = dim(b, abi)?,
            3 => t.density = dim(b, density)?,
            4 => t.multi_abi = dim(b, multi_abi)?,
            5 => t.unsupported.push("テクスチャ圧縮形式"),
            6 => t.unsupported.push("SDK ランタイム"),
            _ => {}
        }
    }
    Ok(t)
}

fn apk_targeting(buf: &[u8]) -> io::Result<Targeting> {
    let mut t = Targeting::default();
    for (no, v) in fields(buf)? {
        let b = bytes_of(&v)?;
        match no {
            1 => t.abi = dim(b, abi)?,
            3 => t.language = dim(b, string)?,
            4 => t.density = dim(b, density)?,
            5 => t.sdk = dim(b, sdk_version)?,
            6 => t.unsupported.push("テクスチャ圧縮形式"),
            7 => t.multi_abi = dim(b, multi_abi)?,
            8 => t.unsupported.push("サニタイザー"),
            9 => t.unsupported.push("デバイス階層"),
            10 => t.unsupported.push("国の設定"),
            11 => t.unsupported.push("デバイスグループ"),
            _ => {}
        }
    }
    Ok(t)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApkKind {
    Split {
        master: bool,
    },
    Standalone,
    /// Instant, system, asset slice, APEX, archived: not installed by devman.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Apk {
    pub path: String,
    pub kind: ApkKind,
    pub targeting: Targeting,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Module {
    pub name: String,
    /// `DeliveryType`: 0 unknown, 1 install time, 2 on demand, 3 fast follow.
    pub delivery: u64,
    /// `FeatureModuleType`: 0 unknown, 1 feature, 2 ML, 3 SDK.
    pub module_type: u64,
    pub on_demand_deprecated: bool,
    /// Installed only when the device has some feature (conditional module).
    pub conditional: bool,
    pub min_sdk: Option<u32>,
    pub apks: Vec<Apk>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Variant {
    pub number: u32,
    pub targeting: Targeting,
    pub modules: Vec<Module>,
}

fn module_targeting(buf: &[u8], m: &mut Module) -> io::Result<()> {
    for (no, v) in fields(buf)? {
        match no {
            1 => {
                let d = dim(bytes_of(&v)?, sdk_version)?;
                m.min_sdk = d.value.first().copied();
            }
            2 | 3 | 5 => m.conditional = true,
            _ => {}
        }
    }
    Ok(())
}

fn apk_set(buf: &[u8]) -> io::Result<Module> {
    let mut m = Module::default();
    for (no, v) in fields(buf)? {
        match no {
            1 => {
                for (n2, v2) in fields(bytes_of(&v)?)? {
                    match n2 {
                        1 => m.name = string(bytes_of(&v2)?)?.unwrap_or_default(),
                        2 => m.on_demand_deprecated = varint_of(&v2)? != 0,
                        5 => module_targeting(bytes_of(&v2)?, &mut m)?,
                        6 => m.delivery = varint_of(&v2)?,
                        7 => m.module_type = varint_of(&v2)?,
                        _ => {}
                    }
                }
            }
            2 => {
                let mut apk = Apk {
                    path: String::new(),
                    kind: ApkKind::Other,
                    targeting: Targeting::default(),
                };
                for (n2, v2) in fields(bytes_of(&v)?)? {
                    match n2 {
                        1 => apk.targeting = apk_targeting(bytes_of(&v2)?)?,
                        2 => apk.path = string(bytes_of(&v2)?)?.unwrap_or_default(),
                        3 => {
                            let mut master = false;
                            for (n3, v3) in fields(bytes_of(&v2)?)? {
                                if n3 == 2 {
                                    master = varint_of(&v3)? != 0;
                                }
                            }
                            apk.kind = ApkKind::Split { master };
                        }
                        4 => apk.kind = ApkKind::Standalone,
                        _ => {}
                    }
                }
                m.apks.push(apk);
            }
            _ => {}
        }
    }
    Ok(m)
}

/// Variants of a `BuildApksResult`.
pub fn parse(buf: &[u8]) -> io::Result<Vec<Variant>> {
    let mut out = Vec::new();
    for (no, v) in fields(buf)? {
        if no != 1 {
            continue;
        }
        let mut var = Variant::default();
        for (n2, v2) in fields(bytes_of(&v)?)? {
            match n2 {
                1 => var.targeting = variant_targeting(bytes_of(&v2)?)?,
                2 => var.modules.push(apk_set(bytes_of(&v2)?)?),
                3 => var.number = u32::try_from(varint_of(&v2)?).unwrap_or(0),
                _ => {}
            }
        }
        out.push(var);
    }
    Ok(out)
}

/// Encoder used by tests to build `toc.pb` files.
#[cfg(test)]
pub mod enc {
    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }
    pub fn num(no: u32, v: u64) -> Vec<u8> {
        let mut o = vec![];
        varint(u64::from(no) << 3, &mut o);
        varint(v, &mut o);
        o
    }
    pub fn msg(no: u32, body: &[u8]) -> Vec<u8> {
        let mut o = vec![];
        varint((u64::from(no) << 3) | 2, &mut o);
        varint(body.len() as u64, &mut o);
        o.extend_from_slice(body);
        o
    }
    pub fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }
    /// `Abi { alias }`
    pub fn abi(no: u32, alias: u64) -> Vec<u8> {
        msg(no, &num(1, alias))
    }
    /// `SdkVersion { min { value } }`
    pub fn sdk(no: u32, min: u64) -> Vec<u8> {
        msg(no, &msg(1, &num(1, min)))
    }
    /// `ScreenDensity { density_alias }`
    pub fn dens(no: u32, alias: u64) -> Vec<u8> {
        msg(no, &num(1, alias))
    }
}

#[cfg(test)]
mod tests {
    use super::enc::{abi, cat, msg, num, sdk};
    use super::{parse, ApkKind};

    #[test]
    fn parses_variants_modules_and_targeting() {
        // Variant: sdk >= 21; module "base" with a master split and two ABI splits.
        let master = msg(
            2,
            &cat(&[msg(2, b"splits/base-master.apk"), msg(3, &num(2, 1))]),
        );
        let arm = msg(
            2,
            &cat(&[
                msg(1, &msg(1, &cat(&[abi(1, 3), abi(2, 5)]))),
                msg(2, b"splits/base-arm64_v8a.apk"),
                msg(3, &[]),
            ]),
        );
        let module = msg(
            2,
            &cat(&[msg(1, &cat(&[msg(1, b"base"), num(6, 1)])), master, arm]),
        );
        let variant = msg(1, &cat(&[msg(1, &msg(1, &sdk(1, 21))), module, num(3, 2)]));
        let toc = cat(&[variant, msg(4, b"com.example")]);
        let v = parse(&toc).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].number, 2);
        assert_eq!(v[0].targeting.sdk.value, vec![21]);
        let m = &v[0].modules[0];
        assert_eq!((m.name.as_str(), m.delivery), ("base", 1));
        assert_eq!(m.apks[0].kind, ApkKind::Split { master: true });
        assert_eq!(m.apks[1].targeting.abi.value, vec!["arm64-v8a"]);
        assert_eq!(m.apks[1].targeting.abi.alternatives, vec!["x86_64"]);
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(parse(&[0x0a, 0x05, 0x01]).is_err());
        assert!(parse(&[0xff; 11]).is_err());
        assert!(parse(&[0x0b]).is_err());
        assert!(parse(&[]).unwrap().is_empty());
    }
}

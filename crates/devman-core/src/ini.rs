//! Minimal `key=value` ini parser (Android AVD files).

use std::collections::BTreeMap;

/// Parse `key=value` lines. Comments (`#`, `;`) and blank lines are skipped.
/// Section headers are ignored. Later keys override earlier ones.
pub fn parse_ini(text: &str) -> BTreeMap<String, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || line.starts_with('[')
        {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic() {
        let m = parse_ini("# c\nfoo = bar\n\nbaz=1=2\n[sec]\n;x\n");
        assert_eq!(m["foo"], "bar");
        assert_eq!(m["baz"], "1=2");
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn handles_bom_crlf_and_override() {
        let m = parse_ini("\u{feff}a=1\r\na=2\r\n");
        assert_eq!(m["a"], "2");
    }

    #[test]
    fn non_ascii_values() {
        let m = parse_ini("path=/home/ユーザー/.android/avd/テスト.avd\n");
        assert!(m["path"].contains("テスト"));
    }
}

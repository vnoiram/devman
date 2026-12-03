//! Host checks that affect speed: hardware acceleration, memory, GPU.

/// Installed physical memory in bytes.
pub fn physical_memory() -> Option<u64> {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            length: u32,
            memory_load: u32,
            total_phys: u64,
            avail_phys: u64,
            total_page_file: u64,
            avail_page_file: u64,
            total_virtual: u64,
            avail_virtual: u64,
            avail_extended_virtual: u64,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
        }
        let mut m = MemoryStatusEx {
            length: std::mem::size_of::<MemoryStatusEx>() as u32,
            memory_load: 0,
            total_phys: 0,
            avail_phys: 0,
            total_page_file: 0,
            avail_page_file: 0,
            total_virtual: 0,
            avail_virtual: 0,
            avail_extended_virtual: 0,
        };
        // SAFETY: `m` is a properly sized MEMORYSTATUSEX with `length` set.
        let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
        ok.then_some(m.total_phys)
    }
    #[cfg(not(windows))]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_meminfo(&text)
    }
}

/// `MemTotal:  16314852 kB` → bytes.
pub fn parse_meminfo(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
        .map(|kb| kb * 1024)
}

/// Default AVD RAM in MB: recent apps on Google Play images need more than
/// 2 GB; give 4 GB when the host has 16 GB or more.
pub fn default_ram_mb(host_memory: Option<u64>) -> u32 {
    match host_memory {
        Some(m) if m >= 15 << 30 => 4096,
        _ => 3072,
    }
}

/// Result of `emulator -accel-check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccelStatus {
    pub usable: bool,
    /// `WHPX`, `KVM`, `AEHD`, `HAXM`, `HVF` when named in the output.
    pub kind: Option<String>,
    pub message: String,
}

/// Parse the `accel:` / `<code>` / `<message>` / `accel` block printed by
/// `emulator -accel-check`. The exact text differs between versions, so the
/// status code and the exit status are both consulted.
pub fn parse_accel_check(out: &str, exit: i32) -> AccelStatus {
    let lines: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.iter().position(|l| *l == "accel:");
    let (code, msg) = match start {
        Some(i) => {
            let code = lines.get(i + 1).and_then(|c| c.parse::<i32>().ok());
            let msg: Vec<&str> = lines
                .iter()
                .skip(i + 2)
                .take_while(|l| **l != "accel")
                .copied()
                .collect();
            (code, msg.join(" "))
        }
        None => (None, lines.join(" ")),
    };
    let usable = code.map_or(exit == 0, |c| c == 0) && exit == 0;
    let upper = msg.to_ascii_uppercase();
    let kind = ["WHPX", "KVM", "AEHD", "HAXM", "HVF", "GVM"]
        .into_iter()
        .find(|k| upper.contains(k))
        .map(str::to_string);
    AccelStatus {
        usable,
        kind,
        message: msg,
    }
}

/// What to do when acceleration is missing (Windows wording).
pub fn accel_help() -> &'static str {
    "ハードウェア仮想化が使えません。Windows の機能で「Windows ハイパーバイザー プラットフォーム」を有効にし、\
     BIOS/UEFI で VT-x / AMD-V（SVM）を有効にしてから再起動してください。Windows Sandbox や仮想マシンの中では使えないことがあります。"
}

/// Whether an emulator log shows the GPU failing to start; switching
/// `hw.gpu.mode` to `swiftshader_indirect` (software) usually helps.
pub fn gpu_failure(log: &str) -> bool {
    const PATTERNS: [&str; 5] = [
        "Failed to initialize GPU",
        "could not initialize OpenglES emulation",
        "Could not initialize emulated framebuffer",
        "Failed to load opengl32",
        "GPU emulation is disabled",
    ];
    PATTERNS.iter().any(|p| log.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_and_ram_default() {
        assert_eq!(
            parse_meminfo("MemTotal:       16314852 kB\nMemFree: 1 kB\n"),
            Some(16314852 * 1024)
        );
        assert_eq!(parse_meminfo("nothing"), None);
        assert_eq!(default_ram_mb(Some(16 << 30)), 4096);
        // "16 GB" machines report a little less than 16 GiB.
        assert_eq!(default_ram_mb(Some((16 << 30) - (400 << 20))), 4096);
        assert_eq!(default_ram_mb(Some(8 << 30)), 3072);
        assert_eq!(default_ram_mb(None), 3072);
        if cfg!(any(windows, target_os = "linux")) {
            assert!(physical_memory().unwrap() > 0);
        }
    }

    #[test]
    fn accel_check_output() {
        let ok = parse_accel_check(
            "accel:\n0\nWHPX(10.0.26100) is installed and usable.\naccel\n",
            0,
        );
        assert!(ok.usable);
        assert_eq!(ok.kind.as_deref(), Some("WHPX"));
        let kvm = parse_accel_check(
            "accel:\n0\nKVM (version 12) is installed and usable.\naccel\n",
            0,
        );
        assert_eq!(kvm.kind.as_deref(), Some("KVM"));
        let bad = parse_accel_check(
            "accel:\n1\nWHPX is not installed or not usable.\naccel\n",
            1,
        );
        assert!(!bad.usable);
        assert!(bad.message.contains("not installed"));
        let odd = parse_accel_check("something went wrong", 2);
        assert!(!odd.usable && odd.kind.is_none());
    }

    #[test]
    fn detects_gpu_failure() {
        assert!(gpu_failure("ERROR | Failed to initialize GPU emulation\n"));
        assert!(!gpu_failure("INFO | boot completed\n"));
    }
}

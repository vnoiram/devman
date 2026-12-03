//! Identify and stop processes devman started earlier (possibly in a
//! previous run). A process id alone is not enough: ids are reused, so a
//! process is only touched when its id, start time and executable name all
//! match what was recorded.

use std::io;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessId {
    pub pid: u32,
    /// Start time in OS units (Windows FILETIME, Linux clock ticks since boot).
    pub start: u64,
    /// Executable file name, lower-cased (`python.exe`).
    pub exe: String,
}

/// Identity of a running process, `None` when it does not exist (or cannot be read).
pub fn identify(pid: u32) -> Option<ProcessId> {
    if pid == 0 {
        return None;
    }
    imp::identify(pid)
}

/// Whether the recorded process is still the same running process.
pub fn is_same(rec: &ProcessId) -> bool {
    identify(rec.pid).is_some_and(|now| now == *rec)
}

/// Stop the recorded process and its children, only if it is still the same
/// process. Returns whether it was stopped.
pub fn stop(rec: &ProcessId) -> io::Result<bool> {
    if !is_same(rec) {
        return Ok(false);
    }
    imp::kill_tree(rec.pid)?;
    Ok(true)
}

#[cfg(windows)]
mod imp {
    use super::ProcessId;
    use std::io;

    type Handle = *mut std::ffi::c_void;
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn CloseHandle(h: Handle) -> i32;
        fn GetProcessTimes(
            h: Handle,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn GetExitCodeProcess(h: Handle, code: *mut u32) -> i32;
        fn QueryFullProcessImageNameW(h: Handle, flags: u32, buf: *mut u16, size: *mut u32) -> i32;
    }

    pub fn identify(pid: u32) -> Option<ProcessId> {
        // SAFETY: plain Win32 calls on a handle we open and close here; buffers
        // are sized as passed.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut code = 0u32;
            let alive = GetExitCodeProcess(h, &mut code) != 0 && code == STILL_ACTIVE;
            let (mut c, mut e, mut k, mut u) = Default::default();
            let times = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0;
            let mut buf = vec![0u16; 1024];
            let mut size = buf.len() as u32;
            let named = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut size) != 0;
            CloseHandle(h);
            if !(alive && times && named) {
                return None;
            }
            let path = String::from_utf16_lossy(&buf[..size as usize]);
            let exe = path.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
            let start = (u64::from(c.high) << 32) | u64::from(c.low);
            Some(ProcessId { pid, start, exe })
        }
    }

    pub fn kill_tree(pid: u32) -> io::Result<()> {
        let tk = crate::syspath::taskkill()?;
        let mut cmd = std::process::Command::new(tk);
        cmd.args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let st = cmd.status()?;
        if st.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("taskkill 失敗 ({st})")))
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::ProcessId;
    use std::io;

    /// Field 22 (`starttime`) of `/proc/<pid>/stat`; the command name in
    /// field 2 may contain spaces and parentheses, so parse after the last `)`.
    pub fn parse_start(stat: &str) -> Option<u64> {
        let rest = &stat[stat.rfind(')')? + 1..];
        // After ")" come fields 3.. ; starttime is field 22 → index 19.
        rest.split_whitespace().nth(19)?.parse().ok()
    }

    pub fn identify(pid: u32) -> Option<ProcessId> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let state = stat[stat.rfind(')')? + 1..].split_whitespace().next()?;
        if state == "Z" || state == "X" {
            return None;
        }
        let start = parse_start(&stat)?;
        let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()?
            .file_name()?
            .to_string_lossy()
            .to_lowercase();
        Some(ProcessId { pid, start, exe })
    }

    pub fn kill_tree(pid: u32) -> io::Result<()> {
        let kill = ["/bin/kill", "/usr/bin/kill"]
            .into_iter()
            .find(|p| std::path::Path::new(p).is_file())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "kill が見つかりません"))?;
        let st = std::process::Command::new(kill)
            .args(["-TERM", &pid.to_string()])
            .status()?;
        if st.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("kill 失敗 ({st})")))
        }
    }

    #[cfg(test)]
    #[test]
    fn parses_proc_stat() {
        let stat = "1234 (my (odd) prog) S 1 1234 1234 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10";
        assert_eq!(parse_start(stat), Some(987654));
        assert_eq!(parse_start("garbage"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_self_and_refuses_mismatch() {
        let me = identify(std::process::id()).expect("own process");
        assert!(is_same(&me));
        let other = ProcessId {
            start: me.start + 1,
            ..me.clone()
        };
        assert!(!is_same(&other));
        // A mismatching record is never stopped (this would kill the test).
        assert!(!stop(&other).unwrap());
        let renamed = ProcessId {
            exe: "not-this.exe".into(),
            ..me
        };
        assert!(!stop(&renamed).unwrap());
        assert!(identify(0).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn stops_a_matching_child() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        // Right after spawn the child may not have exec'd yet and still shows
        // the test binary; wait for the real executable.
        let mut id = identify(child.id()).unwrap();
        for _ in 0..200 {
            if id.exe == "sleep" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            id = identify(child.id()).unwrap();
        }
        assert_eq!(id.exe, "sleep");
        assert!(stop(&id).unwrap());
        let status = child.wait().unwrap();
        assert!(!status.success());
    }
}

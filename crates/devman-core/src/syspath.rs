//! Absolute paths of the OS programs devman starts, so a same-named program
//! earlier in `PATH` (or in the working directory) is never picked up instead.

use std::io;
use std::path::PathBuf;

#[cfg(windows)]
mod win {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
        fn GetSystemWindowsDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }

    fn query(f: unsafe extern "system" fn(*mut u16, u32) -> u32) -> Option<PathBuf> {
        let mut buf = vec![0u16; 512];
        // SAFETY: the buffer is valid for `buf.len()` UTF-16 units.
        let n = unsafe { f(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        (n > 0 && n < buf.len()).then(|| PathBuf::from(OsString::from_wide(&buf[..n])))
    }

    /// `C:\Windows\System32` as reported by the OS (not from an environment variable).
    pub fn system_dir() -> Option<PathBuf> {
        query(GetSystemDirectoryW)
    }

    /// `C:\Windows` as reported by the OS.
    pub fn windows_dir() -> Option<PathBuf> {
        query(GetSystemWindowsDirectoryW)
    }
}

fn not_found(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{what} が見つかりません"))
}

/// Windows PowerShell 5.1 in System32.
pub fn powershell() -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        win::system_dir()
            .map(|d| {
                d.join("WindowsPowerShell")
                    .join("v1.0")
                    .join("powershell.exe")
            })
            .filter(|p| p.is_file())
            .ok_or_else(|| not_found("powershell.exe"))
    }
    #[cfg(not(windows))]
    {
        Err(not_found("powershell.exe"))
    }
}

/// `taskkill.exe` in System32 (stops a whole process tree).
#[cfg(windows)]
pub fn taskkill() -> io::Result<PathBuf> {
    win::system_dir()
        .map(|d| d.join("taskkill.exe"))
        .filter(|p| p.is_file())
        .ok_or_else(|| not_found("taskkill.exe"))
}

/// `wsl.exe` in System32.
pub fn wsl() -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        win::system_dir()
            .map(|d| d.join("wsl.exe"))
            .filter(|p| p.is_file())
            .ok_or_else(|| not_found("wsl.exe"))
    }
    #[cfg(not(windows))]
    {
        Err(not_found("wsl.exe"))
    }
}

/// The program that opens a folder in the desktop's file manager.
pub fn folder_opener() -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        win::windows_dir()
            .map(|d| d.join("explorer.exe"))
            .filter(|p| p.is_file())
            .ok_or_else(|| not_found("explorer.exe"))
    }
    #[cfg(target_os = "macos")]
    {
        first_existing(&["/usr/bin/open"]).ok_or_else(|| not_found("open"))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        // System locations only (root-owned); never the user's PATH.
        first_existing(&["/usr/bin/xdg-open", "/bin/xdg-open"]).ok_or_else(|| not_found("xdg-open"))
    }
}

#[cfg(not(windows))]
fn first_existing(candidates: &[&str]) -> Option<PathBuf> {
    candidates.iter().map(PathBuf::from).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_absolute() {
        if let Ok(p) = folder_opener() {
            assert!(p.is_absolute());
        }
        #[cfg(windows)]
        {
            let p = powershell().unwrap();
            assert!(p.is_absolute() && p.ends_with("powershell.exe"));
            assert!(folder_opener().unwrap().ends_with("explorer.exe"));
            assert!(taskkill().unwrap().is_absolute());
        }
        #[cfg(not(windows))]
        assert!(powershell().is_err());
    }
}

//! External command abstraction so callers can be tested with mocks.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.status == 0
    }
}

pub trait CommandRunner: Send + Sync {
    /// Run to completion, capturing output.
    fn run(&self, program: &Path, args: &[String]) -> io::Result<Output> {
        self.run_with_input(program, args, "")
    }
    /// Like `run`, feeding `input` to the child's stdin (then closing it).
    fn run_with_input(&self, program: &Path, args: &[String], input: &str) -> io::Result<Output>;
    /// Run to completion, reporting each output line (split on `\n` / `\r`,
    /// stderr merged into stdout) as it arrives. Used for progress display.
    fn run_streaming(
        &self,
        program: &Path,
        args: &[String],
        on_line: &mut dyn FnMut(&str),
    ) -> io::Result<i32>;
    /// Start detached; the child must survive this process. Output goes to
    /// `log` (truncated) when given, otherwise is discarded.
    fn spawn_detached(&self, program: &Path, args: &[String], log: Option<&Path>)
        -> io::Result<()>;
}

/// Runs real processes. `JAVA_HOME` can be pointed at a locally installed
/// JDK so `sdkmanager` / `avdmanager` work without a system-wide Java.
#[derive(Debug, Default)]
pub struct SystemRunner {
    java_home: std::sync::RwLock<Option<std::path::PathBuf>>,
    log_file: std::sync::RwLock<Option<std::path::PathBuf>>,
}

impl SystemRunner {
    pub fn set_java_home(&self, dir: Option<std::path::PathBuf>) {
        *self.java_home.write().unwrap() = dir;
    }

    /// Append every external command (arguments, exit status, full output) to `path`.
    pub fn set_log_file(&self, path: Option<std::path::PathBuf>) {
        *self.log_file.write().unwrap() = path;
    }

    fn log(&self, text: &str) {
        use std::io::Write;
        let Some(path) = self.log_file.read().unwrap().clone() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Simple rotation so the log cannot grow without bound.
        if std::fs::metadata(&path)
            .map(|m| m.len() > 2_000_000)
            .unwrap_or(false)
        {
            let _ = std::fs::rename(&path, path.with_extension("log.1"));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = f.write_all(text.as_bytes());
        }
    }

    fn apply_env(&self, cmd: &mut Command) {
        if let Some(h) = self.java_home.read().unwrap().as_ref() {
            cmd.env("JAVA_HOME", h);
        }
    }
}

#[cfg(windows)]
fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}
#[cfg(not(windows))]
fn no_window(_cmd: &mut Command) {}

/// Progress-bar updates (`... 42% ... ETA: 3s`) arrive many times per second;
/// logging each would push useful lines out of the size-limited log.
fn is_progress_tick(line: &str) -> bool {
    line.contains("ETA:") && !line.contains("100%")
}

fn log_progress_line(r: &SystemRunner, line: &str) {
    if !is_progress_tick(line) {
        r.log(&format!("  {line}\n"));
    }
}

impl CommandRunner for SystemRunner {
    fn run_with_input(&self, program: &Path, args: &[String], input: &str) -> io::Result<Output> {
        use std::io::Write;
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.apply_env(&mut cmd);
        no_window(&mut cmd);
        let mut child = cmd.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            // Ignore EPIPE: the child may exit without reading its input.
            let _ = stdin.write_all(input.as_bytes());
        }
        let out = child.wait_with_output()?;
        let result = Output {
            status: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        };
        self.log(&format!(
            "$ {} {}\n[exit {}]\n--- stdout ---\n{}\n--- stderr ---\n{}\n\n",
            program.display(),
            args.join(" "),
            result.status,
            result.stdout.trim_end(),
            result.stderr.trim_end()
        ));
        Ok(result)
    }

    fn run_streaming(
        &self,
        program: &Path,
        args: &[String],
        on_line: &mut dyn FnMut(&str),
    ) -> io::Result<i32> {
        use std::io::Read;
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.apply_env(&mut cmd);
        no_window(&mut cmd);
        let mut child = cmd.spawn()?;
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let mut handles = Vec::new();
        let out = child.stdout.take();
        let err = child.stderr.take();
        for pipe in [
            out.map(|p| Box::new(p) as Box<dyn Read + Send>),
            err.map(|p| Box::new(p) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let tx = tx.clone();
            handles.push(std::thread::spawn(move || {
                let mut pipe = pipe;
                let mut buf = [0u8; 4096];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }));
        }
        drop(tx);
        self.log(&format!("$ {} {}\n", program.display(), args.join(" ")));
        let mut pending = Vec::new();
        for chunk in rx {
            for b in chunk {
                if b == b'\n' || b == b'\r' {
                    if !pending.is_empty() {
                        let line = String::from_utf8_lossy(&pending).trim().to_string();
                        log_progress_line(self, &line);
                        on_line(&line);
                        pending.clear();
                    }
                } else {
                    pending.push(b);
                }
            }
        }
        if !pending.is_empty() {
            let line = String::from_utf8_lossy(&pending).trim().to_string();
            log_progress_line(self, &line);
            on_line(&line);
        }
        for h in handles {
            let _ = h.join();
        }
        let code = child.wait()?.code().unwrap_or(-1);
        self.log(&format!("[exit {code}]\n\n"));
        Ok(code)
    }

    fn spawn_detached(
        &self,
        program: &Path,
        args: &[String],
        log: Option<&Path>,
    ) -> io::Result<()> {
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::null());
        self.apply_env(&mut cmd);
        match log {
            Some(path) => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let f = std::fs::File::create(path)?;
                cmd.stdout(f.try_clone()?).stderr(f);
            }
            None => {
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // New session so the emulator is not killed with our process group.
            unsafe {
                cmd.pre_exec(|| {
                    if libc_setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        // Dropping the Child does not kill it.
        cmd.spawn().map(|_| ())
    }
}

#[cfg(unix)]
extern "C" {
    #[link_name = "setsid"]
    fn libc_setsid() -> i32;
}

#[cfg(all(test, unix))]
mod log_tests {
    use super::*;

    #[test]
    fn commands_are_logged_with_full_output() {
        let dir = std::env::temp_dir().join(format!("devman-runlog-{}", std::process::id()));
        let log = dir.join("devman.log");
        let r = SystemRunner::default();
        r.set_log_file(Some(log.clone()));
        let out = r
            .run(
                Path::new("/bin/sh"),
                &["-c".into(), "echo out; echo err >&2; exit 3".into()],
            )
            .unwrap();
        assert_eq!(out.status, 3);
        r.run_streaming(
            Path::new("/bin/sh"),
            &["-c".into(), "echo line1".into()],
            &mut |_| {},
        )
        .unwrap();
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(
            text.contains("[exit 3]")
                && text.contains("out")
                && text.contains("err")
                && text.contains("line1")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod progress_tests {
    use super::is_progress_tick;

    #[test]
    fn progress_ticks_are_not_logged_except_completion() {
        assert!(is_progress_tick("x.zip [##.]  42% ( 1 MB/ 2 MB) ETA: 3s"));
        assert!(!is_progress_tick("x.zip [###] 100% ( 2 MB/ 2 MB) ETA: 0s"));
        assert!(!is_progress_tick("Warning: something"));
    }
}

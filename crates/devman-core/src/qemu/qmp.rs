//! Minimal QMP client: QEMU is controlled through a named pipe (Windows) or
//! a Unix socket, never TCP, so other users of the machine cannot reach it.

use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// `\\.\pipe\<name>`
    Pipe(String),
    Unix(PathBuf),
}

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

fn connect(ep: &Endpoint) -> io::Result<Box<dyn Stream>> {
    match ep {
        Endpoint::Pipe(name) => {
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!(r"\\.\pipe\{name}"))?;
            Ok(Box::new(f))
        }
        #[cfg(unix)]
        Endpoint::Unix(path) => {
            let s = std::os::unix::net::UnixStream::connect(path)?;
            s.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
            Ok(Box::new(s))
        }
        #[cfg(not(unix))]
        Endpoint::Unix(_) => Err(err("Unix ソケットはこの OS では使えません")),
    }
}

/// Whether QEMU is serving this endpoint. On Windows the pipe is looked up
/// by name without connecting (QEMU's pipe takes one client at a time).
pub fn is_running(ep: &Endpoint) -> bool {
    match ep {
        Endpoint::Pipe(name) => std::fs::read_dir(r"\\.\pipe\")
            .map(|rd| {
                rd.flatten()
                    .any(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
            })
            .unwrap_or(false),
        Endpoint::Unix(_) => connect(ep).is_ok(),
    }
}

/// Read replies until one that answers a command (`return` / `error`);
/// asynchronous `event` lines are skipped.
fn reply<R: BufRead>(r: &mut R) -> io::Result<Value> {
    let mut line = String::new();
    for _ in 0..1000 {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            return Err(err("QMP: 接続が切れました"));
        }
        let v: Value = serde_json::from_str(line.trim()).map_err(|e| err(format!("QMP: {e}")))?;
        if let Some(e) = v.get("error") {
            return Err(err(format!(
                "QMP: {}",
                e.get("desc").and_then(Value::as_str).unwrap_or("error")
            )));
        }
        if let Some(r) = v.get("return") {
            return Ok(r.clone());
        }
    }
    Err(err("QMP: 応答がありません"))
}

/// Run one QMP command over an established stream (greeting, capabilities, command).
pub fn run_session<S: Read + Write>(stream: S, command: &str) -> io::Result<Value> {
    let mut r = BufReader::new(stream);
    let mut greeting = String::new();
    r.read_line(&mut greeting)?;
    let g: Value = serde_json::from_str(greeting.trim()).map_err(|e| err(format!("QMP: {e}")))?;
    if g.get("QMP").is_none() {
        return Err(err("QMP: 想定外の応答です"));
    }
    for cmd in ["qmp_capabilities", command] {
        let msg = json!({ "execute": cmd }).to_string() + "\n";
        r.get_mut().write_all(msg.as_bytes())?;
        r.get_mut().flush()?;
        let v = reply(&mut r);
        // `quit` may close the connection before answering.
        if cmd == "quit" && v.is_err() {
            return Ok(Value::Null);
        }
        let v = v?;
        if cmd == command {
            return Ok(v);
        }
    }
    unreachable!()
}

/// `system_powerdown`, `quit`, `query-status`, ...
pub fn execute(ep: &Endpoint, command: &str) -> io::Result<Value> {
    let stream = connect(ep).map_err(|e| {
        err(format!(
            "QEMU に接続できません（起動していない可能性があります）: {e}"
        ))
    })?;
    run_session(stream, command)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In-memory duplex: reads scripted server lines, records what is written.
    struct Fake {
        input: io::Cursor<Vec<u8>>,
        written: Vec<u8>,
    }
    impl Read for Fake {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.input.read(b)
        }
    }
    impl Write for Fake {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn fake(lines: &str) -> Fake {
        Fake {
            input: io::Cursor::new(lines.as_bytes().to_vec()),
            written: vec![],
        }
    }

    #[test]
    fn session_negotiates_and_skips_events() {
        let f = fake("{\"QMP\":{\"version\":{}}}\n{\"return\":{}}\n{\"event\":\"POWERDOWN\"}\n{\"return\":{\"status\":\"running\"}}\n");
        let v = run_session(f, "query-status").unwrap();
        assert_eq!(v["status"], "running");
    }

    #[test]
    fn session_reports_errors() {
        let f = fake("{\"QMP\":{}}\n{\"return\":{}}\n{\"error\":{\"class\":\"GenericError\",\"desc\":\"nope\"}}\n");
        assert!(run_session(f, "system_powerdown")
            .unwrap_err()
            .to_string()
            .contains("nope"));
        assert!(run_session(fake("hello\n"), "quit").is_err());
        // quit may drop the connection without a reply.
        assert!(run_session(fake("{\"QMP\":{}}\n{\"return\":{}}\n"), "quit").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_endpoint() {
        use std::os::unix::net::UnixListener;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qmp.sock");
        let ep = Endpoint::Unix(path.clone());
        assert!(!is_running(&ep));
        let l = UnixListener::bind(&path).unwrap();
        let t = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = l.accept().unwrap();
                // The probe connection closes at once; ignore its errors.
                let _ = s.write_all(b"{\"QMP\":{}}\n");
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                while r.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
                    let _ = s.write_all(b"{\"return\":{}}\n");
                    line.clear();
                }
            }
        });
        assert!(is_running(&ep));
        execute(&ep, "system_powerdown").unwrap();
        t.join().unwrap();
    }
}

//! Runs one shell command the way a person would, with a time limit.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

pub struct Outcome {
    pub rc: Option<i32>,
    pub out: String,
    pub err: String,
    pub ms: u64,
    pub timed_out: bool,
}

pub type Key = (usize, usize);

/// Run `cmd` on a background thread and send the outcome to `tx`.
pub fn spawn(key: Key, cmd: &'static str, timeout: Duration, tx: Sender<(Key, Outcome)>) {
    thread::spawn(move || {
        let o = run(cmd, timeout);
        let _ = tx.send((key, o));
    });
}

/// `/bin/sh -c '<cmd>'` as the current user, LC_ALL=C, no stdin.
pub fn run(cmd: &str, timeout: Duration) -> Outcome {
    let start = Instant::now();
    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg(cmd)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            return Outcome { rc: Some(127), out: String::new(), err: e.to_string(), ms: 0, timed_out: false };
        }
    };
    let mut so = child.stdout.take().expect("piped stdout");
    let mut se = child.stderr.take().expect("piped stderr");
    let ho = thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let he = thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });

    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(_) => break None,
        }
        if start.elapsed() >= timeout {
            timed_out = true;
            // Kill the whole process group, so pipelines do not linger.
            let _ =
                Command::new("kill").args(["-9", "--", &format!("-{}", child.id())]).stdout(Stdio::null()).stderr(Stdio::null()).status();
            let _ = child.kill();
            break child.wait().ok();
        }
        thread::sleep(Duration::from_millis(10));
    };
    let out = String::from_utf8_lossy(&ho.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&he.join().unwrap_or_default()).into_owned();
    Outcome { rc: status.and_then(|s| s.code()), out, err, ms: start.elapsed().as_millis() as u64, timed_out }
}

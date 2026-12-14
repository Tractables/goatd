//! The command-line tool answers `SIGTERM` by stopping the search and writing
//! what it has, but only once the graph has been read: a `SIGTERM` that
//! arrives while the tool is still reading ends the process.

#![cfg(unix)]

use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

fn terminate(pid: u32) {
    let status = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("run kill");
    assert!(status.success());
}

fn wait_at_most(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let start = Instant::now();
    while start.elapsed() < limit {
        if let Some(status) = child.try_wait().expect("poll goatd") {
            return Some(status);
        }
        sleep(Duration::from_millis(20));
    }
    None
}

#[test]
fn sigterm_while_the_graph_is_read_ends_the_process() {
    for order in ["minfill", "flowcutter", "portfolio"] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_goatd"))
            .args(["-", "--order", order])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn goatd");
        // Long enough for the tool to start and block on its standard input,
        // which stays open.
        sleep(Duration::from_millis(500));
        terminate(child.id());
        let status = wait_at_most(&mut child, Duration::from_secs(10));
        if status.is_none() {
            child.kill().expect("kill goatd");
            child.wait().expect("reap goatd");
        }
        assert_eq!(
            status.and_then(|status| status.signal()),
            Some(libc::SIGTERM),
            "--order {order}: SIGTERM during the graph read did not end the process"
        );
    }
}

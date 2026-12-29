//! The command-line tool answers `SIGTERM` by stopping the search and writing
//! what it has, but only while solving: a `SIGTERM` that arrives while the tool
//! is reading its inputs or writing its output ends the process.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::{sleep, spawn};
use std::time::{Duration, Instant};

use goatd::{Graph, TreeDecomposition};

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

fn scratch(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("cli_sigterm_{test}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the scratch directory");
    dir
}

fn grid(side: u32) -> Graph {
    let mut edges = Vec::with_capacity((2 * side * (side - 1)) as usize);
    for r in 0..side {
        for c in 0..side {
            let v = r * side + c;
            if c + 1 < side {
                edges.push((v, v + 1));
            }
            if r + 1 < side {
                edges.push((v, v + side));
            }
        }
    }
    Graph::new(side * side, edges)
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

#[test]
fn sigterm_while_weights_are_read_ends_the_process() {
    let dir = scratch("weights");
    let gr = dir.join("grid.gr");
    std::fs::write(&gr, grid(3).to_gr()).expect("write the graph");
    let gr_arg = gr.to_str().expect("utf-8 path");

    for order in ["minfill", "mindegree"] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_goatd"))
            .args([
                gr_arg,
                "--order",
                order,
                "--ties",
                "sample",
                "--weights",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn goatd");
        // Long enough for the tool to read the small graph file and block on
        // its standard input waiting for the weights, while stdin stays open.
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
            "--order {order}: SIGTERM during the weights read did not end the process"
        );
    }
}

#[test]
fn sigterm_while_writing_output_ends_the_process() {
    let dir = scratch("write");
    let gr = dir.join("grid.gr");
    std::fs::write(&gr, grid(60).to_gr()).expect("write the graph");
    let gr_arg = gr.to_str().expect("utf-8 path");

    let mut child = Command::new(env!("CARGO_BIN_EXE_goatd"))
        .args([gr_arg, "--order", "mindegree"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn goatd");
    let mut stdout = child.stdout.take().expect("stdout is piped");
    // Reading one byte proves the solve has finished and writing has begun;
    // leaving the rest unread fills the pipe so the writer blocks.
    let mut first = [0u8; 1];
    stdout
        .read_exact(&mut first)
        .expect("goatd started writing the decomposition");

    terminate(child.id());
    let status = wait_at_most(&mut child, Duration::from_secs(10));
    if status.is_none() {
        child.kill().expect("kill goatd");
        child.wait().expect("reap goatd");
    }
    drop(stdout);
    assert_eq!(
        status.and_then(|status| status.signal()),
        Some(libc::SIGTERM),
        "SIGTERM during a blocked stdout write did not end the process"
    );
}

#[test]
fn sigterm_during_a_solve_stops_early_and_writes_a_valid_decomposition() {
    let dir = scratch("solve");
    let graph = grid(60);
    let gr = dir.join("grid.gr");
    std::fs::write(&gr, graph.to_gr()).expect("write the graph");
    let gr_arg = gr.to_str().expect("utf-8 path");

    // The grid is bipartite, so leaving the lift on would spend a silent
    // sub-run before the first trace line arrives.
    let start = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_goatd"))
        .args([
            gr_arg,
            "--order",
            "portfolio",
            "--budget",
            "30000",
            "--no-bipartite-lift",
            "--trace",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn goatd");
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");

    // Drain stdout on a second thread so a large decomposition cannot fill
    // the pipe and block goatd before stderr reaches EOF.
    let stdout_reader = spawn(move || {
        let mut output = String::new();
        stdout
            .read_to_string(&mut output)
            .expect("read goatd stdout");
        output
    });

    let mut signalled = false;
    let mut trace = String::new();
    for line in BufReader::new(stderr).lines() {
        let line = line.expect("read goatd stderr");
        trace.push_str(&line);
        trace.push('\n');
        if !signalled && line.starts_with("c trace ") {
            terminate(pid);
            signalled = true;
        }
    }

    let status = child.wait().expect("wait for goatd");
    let elapsed = start.elapsed();
    let output = stdout_reader.join().expect("join stdout reader");

    assert!(
        signalled,
        "expected at least one c trace line; stderr:\n{trace}"
    );
    assert!(
        status.success(),
        "SIGTERM during a solve should exit 0, got {status:?}; stderr:\n{trace}"
    );
    assert!(
        elapsed < Duration::from_secs(20),
        "SIGTERM should stop well before the 30 s budget, took {elapsed:?}; stderr:\n{trace}"
    );
    let td = TreeDecomposition::from_td(&output).expect("goatd wrote a well-formed .td");
    td.validate(&graph)
        .expect("the decomposition written after SIGTERM is valid");
}

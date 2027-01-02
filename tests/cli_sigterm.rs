//! The command-line tool answers `SIGTERM` by stopping the search and writing
//! what it has. A `SIGTERM` that arrives while reading inputs or while blocked
//! writing to a non-regular output (such as a pipe) ends the process; a
//! `SIGTERM` that arrives while writing to a regular file lets the write finish
//! so a flush-grace signal cannot truncate the `.td`.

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

fn disjoint_grids(copies: u32, side: u32) -> Graph {
    let per_grid = side * side;
    let mut edges = Vec::with_capacity((copies * 2 * side * (side - 1)) as usize);
    for copy in 0..copies {
        let base = copy * per_grid;
        for r in 0..side {
            for c in 0..side {
                let v = base + r * side + c;
                if c + 1 < side {
                    edges.push((v, v + 1));
                }
                if r + 1 < side {
                    edges.push((v, v + side));
                }
            }
        }
    }
    Graph::new(copies * per_grid, edges)
}

#[test]
fn sigterm_while_writing_to_regular_file_finishes_valid_decomposition() {
    let dir = scratch("regular_file");
    // 140 disjoint 20x20 grids: fast to solve with mindegree while emitting an
    // ~8 MB .td so a poll catches the writer mid-flush in both debug and release.
    let graph = disjoint_grids(140, 20);
    let gr = dir.join("grids.gr");
    std::fs::write(&gr, graph.to_gr()).expect("write the graph");
    let gr_arg = gr.to_str().expect("utf-8 path");

    for use_out_flag in [true, false] {
        let label = if use_out_flag {
            "out_flag"
        } else {
            "stdout_file"
        };
        let out_path = dir.join(format!("{label}.td"));
        let _ = std::fs::remove_file(&out_path);

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_goatd"));
        cmd.args([gr_arg, "--order", "mindegree"])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        if use_out_flag {
            cmd.args(["--out", out_path.to_str().expect("utf-8 path")])
                .stdout(Stdio::null());
        } else {
            let file = std::fs::File::create(&out_path).expect("create stdout target file");
            cmd.stdout(Stdio::from(file));
        }

        let mut child = cmd.spawn().expect("spawn goatd");
        let pid = child.id();

        let start = Instant::now();
        let mut signalled = false;
        while start.elapsed() < Duration::from_secs(30) {
            let len = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            if len > 0 {
                // SAFETY: `pid` is the live child spawned above.
                let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
                assert_eq!(rc, 0, "{label}: libc::kill failed");
                signalled = true;
                break;
            }
            if child.try_wait().expect("poll goatd").is_some() {
                break;
            }
            sleep(Duration::from_micros(100));
        }

        let status = wait_at_most(&mut child, Duration::from_secs(30));
        if status.is_none() {
            child.kill().expect("kill goatd");
            child.wait().expect("reap goatd");
        }
        let status = status.expect("goatd finished writing the decomposition");
        assert!(
            signalled,
            "{label}: expected output file to grow before goatd exited"
        );
        assert!(
            status.success(),
            "{label}: SIGTERM during regular-file write should exit 0, got {status:?}"
        );
        let output = std::fs::read_to_string(&out_path).expect("read written .td");
        let td = TreeDecomposition::from_td(&output)
            .unwrap_or_else(|e| panic!("{label}: truncated or malformed .td ({e})"));
        td.validate(&graph)
            .unwrap_or_else(|e| panic!("{label}: invalid .td after SIGTERM ({e})"));
    }
}

#[test]
fn sigterm_while_blocked_on_pipe_after_solve_sigterm_ends_the_process() {
    let dir = scratch("blocked_pipe_after_solve_term");
    let gr = dir.join("grid.gr");
    std::fs::write(&gr, grid(60).to_gr()).expect("write the graph");
    let gr_arg = gr.to_str().expect("utf-8 path");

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

    // Stop the solve with a first SIGTERM once the first trace line arrives,
    // leaving `stop_flag` set when goatd enters output writing.
    let mut stderr_reader = BufReader::new(stderr);
    let mut signalled = false;
    let mut line = String::new();
    loop {
        line.clear();
        let n = stderr_reader.read_line(&mut line).expect("read stderr");
        if n == 0 {
            break;
        }
        if line.starts_with("c trace ") {
            terminate(pid);
            signalled = true;
            break;
        }
    }
    assert!(signalled, "expected at least one c trace line");
    let stderr_drain = spawn(move || {
        let mut rest = String::new();
        let _ = stderr_reader.read_to_string(&mut rest);
    });

    // Reading one byte proves the solve stopped and writing to the pipe began;
    // leaving the rest unread fills the pipe so the pipe writer blocks.
    let mut first = [0u8; 1];
    stdout
        .read_exact(&mut first)
        .expect("goatd started writing to stdout after solve SIGTERM");
    sleep(Duration::from_millis(100));

    terminate(pid);
    let status = wait_at_most(&mut child, Duration::from_secs(10));
    if status.is_none() {
        child.kill().expect("kill goatd");
        child.wait().expect("reap goatd");
    }
    drop(stdout);
    let _ = stderr_drain.join();
    assert_eq!(
        status.and_then(|status| status.signal()),
        Some(libc::SIGTERM),
        "second SIGTERM during a blocked pipe write did not end the process"
    );
}

#[test]
fn sigterm_during_solve_skips_refine_and_writes_valid_decomposition() {
    let dir = scratch("refine_skip");
    let graph = grid(60);
    let gr = dir.join("grid.gr");
    std::fs::write(&gr, graph.to_gr()).expect("write the graph");
    let gr_arg = gr.to_str().expect("utf-8 path");

    // Unbudgeted portfolio accepts `--refine`; after SIGTERM stops the solve,
    // main must skip `refine_with_flowcutter` rather than launching an
    // unbudgeted FlowCutter refinement pass.
    let start = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_goatd"))
        .args([gr_arg, "--order", "portfolio", "--trace", "--refine"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn goatd");
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");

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
        "SIGTERM during --refine solve should exit 0, got {status:?}; stderr:\n{trace}"
    );
    assert!(
        elapsed < Duration::from_secs(20),
        "SIGTERM must skip --refine and exit promptly, took {elapsed:?}; stderr:\n{trace}"
    );
    let td = TreeDecomposition::from_td(&output).expect("goatd wrote a well-formed .td");
    td.validate(&graph)
        .expect("the decomposition written after SIGTERM with --refine is valid");
}

//! `goatd`: a PACE `.gr` graph in, a `.td` tree decomposition out, by any of
//! the library's routes.
//!
//! Owns process I/O, solver dispatch, stderr trace formatting, Unix `SIGTERM`
//! installation/restoration, and translating [`cli::CliError`] or runtime
//! failures into process exit codes.

mod cli;

#[cfg(test)]
mod tests;

use std::io::{BufWriter, Read, Write};
#[cfg(unix)]
use std::os::unix::io::{AsFd, AsRawFd, RawFd};
use std::process::exit;
use std::sync::atomic::Ordering;

use goatd::decomposition::refine_with_flowcutter;
use goatd::elimination::{Order, decompose as eliminate};
use goatd::flowcutter::{Budget, decompose as flowcutter};
use goatd::portfolio::{
    CandidateOutcome, CandidateTrace, Pass, Stage, decompose as portfolio,
    decompose_traced as portfolio_traced,
};
use goatd::{Graph, TreeDecomposition, stop_flag};

use cli::{Args, CliError, Method, USAGE, parse_args};

fn fail(msg: &str) -> ! {
    eprintln!("goatd: {msg}");
    exit(1)
}

fn read_input(path: &str) -> String {
    let mut text = String::new();
    let result = if path == "-" {
        std::io::stdin().read_to_string(&mut text)
    } else {
        std::fs::File::open(path).and_then(|mut f| f.read_to_string(&mut text))
    };
    if let Err(e) = result {
        fail(&format!("cannot read {path}: {e}"));
    }
    text
}

/// One weight per vertex, one per line, in vertex order.
fn read_weights(path: &str, num_vertices: u32) -> Vec<u32> {
    let text = read_input(path);
    let weights: Vec<u32> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('c'))
        .map(|l| {
            l.parse()
                .unwrap_or_else(|_| fail(&format!("{path}: not a vertex weight: {l:?}")))
        })
        .collect();
    if weights.len() != num_vertices as usize {
        fail(&format!(
            "{path}: {} weights for a graph of {num_vertices} vertices",
            weights.len()
        ));
    }
    weights
}

fn construct(args: &Args, graph: &Graph, weights: Option<Vec<u32>>) -> TreeDecomposition {
    let seed = args.seed.unwrap_or(0);
    let budget = args.budget;
    let result = match args.order {
        Method::MinFill | Method::MinDegree => {
            let weights = args
                .sample
                .then(|| weights.unwrap_or_else(|| vec![1; graph.num_vertices() as usize]));
            let config = match (args.order, weights.as_deref()) {
                (Method::MinFill, None) => Order::MinFill,
                (Method::MinFill, Some(weights)) => Order::MinFillSampled { weights },
                (_, None) => Order::MinDegree,
                (_, Some(weights)) => Order::MinDegreeSampled { weights },
            };
            eliminate(graph, config, seed, budget)
        }
        Method::NestedDissection => eliminate(graph, Order::NestedDissection, seed, budget),
        Method::FlowCutter => flowcutter(graph, Budget::standalone(budget, args.steps)),
        Method::MergeLoop => goatd::decomposition::decompose_by_merging(graph, seed, budget),
        // A traced run computes each candidate's shape numbers, which is a pass
        // over its bags. Without --trace there is nowhere to report them, so
        // the untraced run does not ask for them.
        Method::Portfolio if !args.trace => {
            let weights = vec![1; graph.num_vertices() as usize];
            portfolio(graph, &weights, seed, args.portfolio)
        }
        Method::Portfolio => {
            let weights = vec![1; graph.num_vertices() as usize];
            let mut winner = None;
            let mut report = |candidate: CandidateTrace| {
                print_candidate(&candidate);
                if let CandidateOutcome::Produced { best: true, .. } = candidate.outcome {
                    winner = Some((candidate.stage, candidate.seed, candidate.pass));
                }
            };
            let result = portfolio_traced(graph, &weights, seed, args.portfolio, &mut report);
            if result.is_ok()
                && let Some((stage, seed, pass)) = winner
            {
                eprintln!("c trace winner {}", format_candidate_id(stage, seed, pass));
            }
            result
        }
    };
    result.unwrap_or_else(|error| fail(&error.to_string()))
}

/// Candidate identity shared by `c trace candidate=…` and `c trace winner …`.
fn format_candidate_id(stage: Stage, seed: u64, pass: Pass) -> String {
    let mut id = format!("candidate={stage} seed={seed}");
    match pass {
        Pass::Only => {}
        Pass::Plain => id.push_str(" pass=plain"),
        // A hedge of one weighting reports every modified candidate as stage 0,
        // so only a series says which stage a candidate came from.
        Pass::Modified { index: 0 } => id.push_str(" pass=modified"),
        Pass::Modified { index } => id.push_str(&format!(" pass=modified:{index}")),
    }
    id
}

/// `c trace candidate=…`, on stderr so it does not touch the decomposition.
fn print_candidate(candidate: &CandidateTrace) {
    let mut line = format!(
        "c trace {}",
        format_candidate_id(candidate.stage, candidate.seed, candidate.pass)
    );
    match candidate.outcome {
        CandidateOutcome::Produced {
            width,
            total_bag_size,
            shape,
            ..
        } => {
            line.push_str(&format!(" width={width} bags={total_bag_size}"));
            if let Some(shape) = shape {
                line.push_str(&format!(
                    " bag-mass={:.2} max-separator={}",
                    shape.bag_mass, shape.max_separator
                ));
            }
        }
        CandidateOutcome::SamplingStopped {
            restarts,
            last_improvement,
            left,
        } => {
            line.push_str(&format!(" outcome=sampling-stopped restarts={restarts}"));
            match last_improvement {
                Some(index) => line.push_str(&format!(" last-improvement={index}")),
                None => line.push_str(" last-improvement=none"),
            }
            match left {
                Some(duration) => {
                    line.push_str(&format!(" left-ms={}", duration.as_millis()));
                }
                None => line.push_str(" left-ms=none"),
            }
        }
        CandidateOutcome::TailBounded {
            window,
            patience,
            spent,
        } => line.push_str(&format!(
            " outcome=tail-bounded window-ms={} patience-ms={} spent-ms={}",
            window.as_millis(),
            patience.as_millis(),
            spent.as_millis()
        )),
        CandidateOutcome::WidthAborted => line.push_str(" outcome=aborted"),
        CandidateOutcome::DeadlineReached => line.push_str(" outcome=deadline"),
        CandidateOutcome::NotStarted => line.push_str(" outcome=not-started"),
        CandidateOutcome::StageSkipped {
            projected,
            spent,
            allowance,
        } => line.push_str(&format!(
            " outcome=skipped projected={}ms spent={}ms allowance={}ms",
            projected.as_millis(),
            spent.as_millis(),
            allowance.as_millis()
        )),
    }
    eprintln!("{line} ms={}", candidate.elapsed.as_millis());
}

/// Ask the library to stop. The handler stores one byte and does nothing else,
/// so it is safe to run from a signal.
#[cfg(unix)]
extern "C" fn on_terminate(_signal: std::os::raw::c_int) {
    stop_flag().store(true, Ordering::Relaxed);
}

/// Answer `SIGTERM` by stopping the search rather than by dying, so a caller
/// that runs the tool under a wall clock still gets the decomposition found so
/// far. Installed once the inputs have been read, so a `SIGTERM` during
/// argument parsing or input reading keeps the default behaviour of ending the
/// process.
#[cfg(unix)]
fn install_terminate_handler() {
    // SAFETY: `action` is fully initialized below, and the handler only stores
    // into an atomic. `sigaction` is given a valid pointer and a null old-action
    // pointer.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_terminate as *const () as usize;
        libc::sigemptyset(&raw mut action.sa_mask);
        action.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGTERM, &raw const action, std::ptr::null_mut());
    }
}

#[cfg(not(unix))]
fn install_terminate_handler() {}

/// Restore the default `SIGTERM` action so a blocked non-regular output write
/// ends the process on `SIGTERM`.
#[cfg(unix)]
fn restore_terminate_handler() {
    // SAFETY: `action` is fully initialized below with `SIG_DFL`. `sigaction`
    // is given a valid pointer and a null old-action pointer.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&raw mut action.sa_mask);
        libc::sigaction(libc::SIGTERM, &raw const action, std::ptr::null_mut());
    }
}

/// Whether `fd` refers to a regular file rather than a pipe, FIFO, socket, or
/// terminal.
#[cfg(unix)]
fn is_regular_file(fd: RawFd) -> bool {
    // SAFETY: `stat` is zeroed before `fstat` writes into it; `fstat` checks
    // `fd` validity and returns -1 on error.
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &raw mut stat) == 0 && (stat.st_mode & libc::S_IFMT) == libc::S_IFREG
    }
}

#[cfg(unix)]
fn write_output<W: Write + AsFd>(td: &TreeDecomposition, writer: W) -> std::io::Result<()> {
    if !is_regular_file(writer.as_fd().as_raw_fd()) {
        // Restore SIG_DFL for non-regular descriptors (pipes, FIFOs, sockets,
        // terminals) so a SIGTERM during output writing ends a blocked write.
        // Regular files keep `on_terminate` installed through output writing so
        // a SIGTERM arriving during flush grace cannot truncate the `.td`.
        restore_terminate_handler();
    }
    write_decomposition(td, writer)
}

#[cfg(not(unix))]
fn write_output(td: &TreeDecomposition, writer: impl Write) -> std::io::Result<()> {
    write_decomposition(td, writer)
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(&argv) {
        Ok(args) => args,
        Err(CliError::Help) => {
            print!("{USAGE}");
            return;
        }
        Err(CliError::Usage(msg)) => {
            eprintln!("goatd: {msg}\n\n{USAGE}");
            exit(2);
        }
    };

    let graph = Graph::from_gr(&read_input(&args.input))
        .unwrap_or_else(|e| fail(&format!("{}: {e}", args.input)));
    let weights = args
        .weights
        .as_deref()
        .map(|path| read_weights(path, graph.num_vertices()));

    // Not before the reads: a SIGTERM while reading the graph or weights must
    // end the process, not leave it blocked on input with the stop flag set.
    install_terminate_handler();
    let mut td = construct(&args, &graph, weights);
    if args.refine && !stop_flag().load(Ordering::Relaxed) {
        // The budget is a deadline per phase, as it is for every other phase
        // the usage text lists. Giving the pass what the construction left of
        // one shared budget made it a no-op on every graph the construction
        // did not finish early, which is the graph it is wanted on.
        td = refine_with_flowcutter(td, &graph, args.budget)
            .unwrap_or_else(|error| fail(&error.to_string()));
    }

    let written = match &args.out {
        Some(path) => std::fs::File::create(path)
            .and_then(|file| write_output(&td, file))
            .map_err(|e| format!("cannot write {path}: {e}")),
        None => write_output(&td, std::io::stdout().lock())
            .map_err(|e| format!("cannot write to stdout: {e}")),
    };
    if let Err(e) = written {
        fail(&e);
    }
}

fn write_decomposition(td: &TreeDecomposition, writer: impl Write) -> std::io::Result<()> {
    let mut writer = BufWriter::new(writer);
    td.write_td(&mut writer)?;
    writer.flush()
}

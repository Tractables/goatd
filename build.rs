//! Build script: compiles the vendored FlowCutter tree-decomposition builder
//! (`vendor/treedecomp/`, BSD-2) into one static archive. It is always built —
//! there is no configuration in which this crate ships without it.

use std::path::Path;
use std::process::{Command, Stdio};

fn main() {
    // docs.rs builds documentation, not a binary: rustdoc type-checks the crate
    // and never links it, so the `extern "C"` declarations resolve to nothing.
    // `DOCS_RS` is set by docs.rs itself; a normal build never takes this path.
    println!("cargo:rerun-if-env-changed=DOCS_RS");
    if std::env::var_os("DOCS_RS").is_some() {
        return;
    }

    let mut build = cc::Build::new();
    configure_cxx(&mut build);

    build
        .cpp(true)
        // `cc` spells this per toolchain: `-std=c++20` GNU-style, `/std:c++20` MSVC.
        .std("c++20")
        .opt_level(3)
        .define("NDEBUG", None)
        .warnings(false)
        .include("vendor/treedecomp")
        .include("vendor/treedecomp/upstream")
        .include("vendor/treedecomp/upstream/flow-cutter-pace17/src")
        .file("vendor/treedecomp/ffi.cpp")
        .file("vendor/treedecomp/heap_selftest.cpp")
        .file("vendor/treedecomp/upstream/IFlowCutter.cpp")
        .file("vendor/treedecomp/upstream/TreeDecomposition.cpp")
        .file("vendor/treedecomp/upstream/flow-cutter-pace17/src/cell.cpp")
        .file("vendor/treedecomp/upstream/flow-cutter-pace17/src/greedy_order.cpp");
    // Left out of the upstream tree: `pace.cpp` (holds the upstream binary's
    // `main`), `graph.cpp`, and `tree_decomposition.cpp` (unused by the FFI
    // entry points).

    if let Err(err) = build.try_compile("treedecomp") {
        eprintln!(
            "\n\nfailed to build goatd's vendored FlowCutter: {err}\n\
             FlowCutter needs a C++20 compiler (GCC 11 or newer, or Clang 14 or newer); \
             install one or name it in CXX or GOATD_CXX.\n"
        );
        std::process::exit(1);
    }

    println!("cargo:rerun-if-changed=vendor/treedecomp/");
}

/// Configures the C++ compiler on `build`.
///
/// A non-blank `GOATD_CXX` wins everywhere and is handed to `cc` via
/// `CXX_<target>` so `cc` handles wrappers (`ccache g++-12`), extra flags, and
/// paths with spaces the same way it does for `CXX`. Otherwise, a compiler
/// named in the variables `cc` reads (`CXX` and its target-specific forms) is
/// left to `cc`. Otherwise, on native Linux (`HOST == TARGET` and Linux
/// target), where the default `g++` can predate C++20 (Ubuntu 20.04 ships
/// GCC 9), probe versioned `g++-15` down to `g++-11`; if none exist, leave
/// `cc` to pick `c++`, falling back to `g++` or `clang++` only if `c++` itself
/// is absent. Elsewhere (cross-compiles, macOS, Windows, Emscripten), leave
/// `cc` to pick the target's own compiler.
fn configure_cxx(build: &mut cc::Build) {
    println!("cargo:rerun-if-env-changed=GOATD_CXX");
    let goatd_cxx = std::env::var("GOATD_CXX").ok();
    if let Some(cxx) = goatd_cxx
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        assert!(
            have(cxx),
            "goatd's vendored FlowCutter needs a C++20 compiler, and `{cxx}` does not run — \
             install one (GCC 11 or newer, or Clang 14 or newer), or name another in CXX \
             or GOATD_CXX."
        );
        // `cc::Build::compiler` takes one executable path and does not split
        // wrappers or flags; setting `CXX_<target>` lets `cc`'s env parser
        // handle both while still taking precedence over `CXX` and its other
        // target-specific forms.
        if let Ok(target) = std::env::var("TARGET") {
            // SAFETY: `build.rs` has not spawned any threads yet.
            unsafe { std::env::set_var(format!("CXX_{target}"), cxx) };
        } else {
            build.compiler(cxx);
        }
        return;
    }

    if let Some(cxx) = find_cxx() {
        build.compiler(cxx);
    }
}

fn find_cxx() -> Option<String> {
    if cxx_from_env() {
        return None;
    }
    if !is_native_linux() {
        return None;
    }
    for v in ["15", "14", "13", "12", "11"] {
        let candidate = format!("g++-{v}");
        if have(&candidate) {
            return Some(candidate);
        }
    }
    if have("c++") {
        return None;
    }
    for candidate in ["g++", "clang++"] {
        if have(candidate) {
            return Some(candidate.into());
        }
    }
    None
}

fn is_native_linux() -> bool {
    // `CARGO_CFG_TARGET_OS` is the target's OS, not the host's; require
    // `HOST == TARGET` so cross-compiles to Linux still use `cc`'s
    // cross-compiler lookup rather than host `g++-*`.
    std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && matches!(
            (std::env::var("HOST"), std::env::var("TARGET")),
            (Ok(host), Ok(target)) if host == target
        )
}

/// Whether `cc` would take the C++ compiler from the environment. It reads
/// `CXX_<target>`, `CXX_<target with underscores>`, `HOST_CXX` (`TARGET_CXX`
/// when cross-compiling) and `CXX`, in that order; the first one set decides,
/// and an empty value means `cc`'s default. Each is a rerun trigger here,
/// since `cc` does not read them, and so does not report them, when this
/// script names the compiler.
fn cxx_from_env() -> bool {
    let target = std::env::var("TARGET").unwrap_or_default();
    let host = std::env::var("HOST").unwrap_or_default();
    let kind = if host == target { "HOST" } else { "TARGET" };
    let names = [
        format!("CXX_{target}"),
        format!("CXX_{}", target.replace(['-', '.'], "_")),
        format!("{kind}_CXX"),
        "CXX".to_string(),
    ];
    for name in &names {
        println!("cargo:rerun-if-env-changed={name}");
    }
    names
        .iter()
        .find_map(std::env::var_os)
        .is_some_and(|cxx| !cxx.to_string_lossy().trim().is_empty())
}

fn have(tool: &str) -> bool {
    let program = if is_existing_file(tool) {
        tool
    } else {
        let Some(first) = tool.split_whitespace().next() else {
            return false;
        };
        first
    };
    Command::new(program)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn is_existing_file(path: &str) -> bool {
    if Path::new(path).is_file() {
        return true;
    }
    let ext = std::env::consts::EXE_EXTENSION;
    !ext.is_empty() && Path::new(&format!("{path}.{ext}")).is_file()
}

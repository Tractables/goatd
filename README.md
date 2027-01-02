# goatd: Greatest Of All Tree Decompositions

<p align="center">
  <img src="docs/logo.png" alt="goatd logo" width="280">
</p>

<p align="center">
  <a href="https://tractables.github.io/goatd/"><img
     src="https://img.shields.io/badge/run-in%20the%20browser-blue" alt="Run in the browser"></a>
  <a href="https://tractables.github.io/goatd/comparison/"><img
     src="https://img.shields.io/badge/benchmark-solver%20comparison-brightgreen" alt="Solver comparison"></a>
  <a href="https://crates.io/crates/goatd"><img
     src="https://img.shields.io/crates/v/goatd.svg" alt="crates.io"></a>
  <a href="https://pypi.org/project/goatd/"><img
     src="https://img.shields.io/pypi/v/goatd.svg" alt="PyPI"></a>
  <a href="https://github.com/Tractables/goatd/releases/latest"><img
     src="https://img.shields.io/github/v/release/Tractables/goatd" alt="GitHub release"></a>
  <a href="https://github.com/Tractables/goatd/actions/workflows/ci.yml"><img
     src="https://github.com/Tractables/goatd/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://docs.rs/goatd"><img
     src="https://docs.rs/goatd/badge.svg" alt="docs.rs"></a>
</p>

goatd computes narrow tree decompositions of graphs. It ships as a single-threaded Rust library and command-line solver with Python, C/C++, and WebAssembly bindings, and it also runs directly [in the browser](https://tractables.github.io/goatd/).

On 9,413 hard component graphs derived from Model Counting Competition benchmarks (10 seconds per graph on one CPU), goatd returns a nontrivial decomposition on 99.4% of graphs, matches or beats every tested public solver on 98.4%, and finds a strictly narrower decomposition than all seven other solvers combined on 89.4%. Every graph, solver curve, and instance record can be browsed on the [interactive solver comparison](https://tractables.github.io/goatd/comparison/).

## Benchmark results

Each solver runs at its own documented best-width setting (for HTD, `--opt width --iterations 0 --strategy challenge`) for 10 seconds on one CPU with an 8 GiB memory limit, and every decomposition is checked by the same validator.

<!-- Generated table; 9,413 selected graphs. -->

| Solver | Nontrivial | Exact best | Within +1 | Within +4 |
| --- | ---: | ---: | ---: | ---: |
| goatd portfolio | **9,360 (99.4%)** | **9,267 (98.4%)** | **9,320 (99.0%)** | **9,336 (99.2%)** |
| HTD | 9,203 (97.8%) | 625 (6.6%) | 1,654 (17.6%) | 5,785 (61.5%) |
| Jdrasil heuristic | 9,095 (96.6%) | 377 (4.0%) | 1,034 (11.0%) | 4,357 (46.3%) |
| Tamaki PACE 2017 | 8,240 (87.5%) | 305 (3.2%) | 739 (7.9%) | 2,658 (28.2%) |
| FlowCutter PACE 2017 | 9,115 (96.8%) | 175 (1.9%) | 250 (2.7%) | 1,226 (13.0%) |
| NetworkX min-degree | 8,999 (95.6%) | 116 (1.2%) | 138 (1.5%) | 188 (2.0%) |
| NetworkX min-fill | 8,279 (88.0%) | 40 (0.4%) | 91 (1.0%) | 893 (9.5%) |
| Arboretum heuristic | 5,549 (59.0%) | 23 (0.2%) | 54 (0.6%) | 595 (6.3%) |

Out of the 9,413 graphs, 9,360 receive a valid nontrivial decomposition from at least one solver, and goatd solves all 9,360 of them (no baseline solves a graph that goatd misses). Against HTD directly, goatd is narrower on 8,551 graphs, tied on 623, wider on 29, and solves 157 graphs where HTD times out. Against Jdrasil, FlowCutter, and Tamaki, goatd is narrower on 8,693, 8,935, and 7,934 graphs, with 11, 29, and 35 losses. goatd is uniquely narrowest across the whole field on 8,418 graphs (89.4%), versus 35 for Tamaki, 26 for FlowCutter, and 23 for HTD.

Graphs where a pinned NetworkX min-degree run already finds width below 30 are omitted from this table so easy instances do not dominate the counts. "Nontrivial" is a validated decomposition narrower than `|V| - 1`; "exact best" is the narrowest width among the eight displayed solvers, not a proven optimum. Full methodology, head-to-head tables, and library baselines (`igraph`, `pyAgrum`, `NetworkX`, `pgmpy`) are in [docs/evaluation.md](docs/evaluation.md), and all 17,044 graph views are online at [tractables.github.io/goatd/comparison](https://tractables.github.io/goatd/comparison/).

## Quick start

### Command line

```sh
cargo install goatd
goatd graph.gr --budget 5000 > graph.td
```

`goatd` reads PACE `.gr` graphs, writes validated PACE `.td` decompositions, and runs the portfolio by default. `--budget` sets a soft limit in milliseconds and ends the run at twice that limit; omitting it runs a finite count-bounded schedule instead. Run `goatd --help` for individual orders, seeds, vertex weights, and refinement flags, or try the solver [in the browser](https://tractables.github.io/goatd/).

### Python

```sh
pip install goatd
```

```python
import goatd

graph = goatd.Graph(4, [(0, 1), (1, 2), (2, 3), (3, 0), (0, 2)])
td = goatd.decompose(graph, budget_ms=100)
print(td.treewidth, td.bags)
```

Python calls release the GIL for the entire solve so multiple graphs can run across threads. Options, PACE I/O, validation, and FlowCutter refinement are documented in [bindings/python/README.md](bindings/python/README.md).

### Rust

Add `goatd = "0.3"` to `Cargo.toml`:

```rust
use std::time::Duration;
use goatd::Graph;
use goatd::portfolio::decompose_standard;

let graph = Graph::new(4, [(0, 1), (1, 2), (2, 3), (3, 0), (0, 2)]);
let td = decompose_standard(&graph, 0, Some(Duration::from_millis(100)))?;
assert_eq!(td.treewidth(), 2);
```

Run `cargo run --example basic` for a full PACE I/O example ([examples/basic.rs](examples/basic.rs)), or see the API reference on [docs.rs](https://docs.rs/goatd).

### C, C++, and WebAssembly

Prebuilt archives, headers, and linking notes are in [bindings/c/README.md](bindings/c/README.md); browser and Emscripten build instructions are in [bindings/wasm/README.md](bindings/wasm/README.md).

## How it works

No single tree-decomposition heuristic wins across all graph shapes and sizes. goatd runs one shared reduction pass, then coordinates greedy elimination orders (min-degree, min-fill, relative fill, and cardinality searches), multilevel nested dissection, FlowCutter separators, bipartite projection lifting, bag-pool recombination and merging, minimalization, and vertex reinsertion under one time budget, keeping the narrowest decomposition found. [docs/algorithms.md](docs/algorithms.md) describes each construction and where it departs from the published literature.

## Documentation

- [Evaluation](docs/evaluation.md): corpus, protocol, head-to-head tables, and library baselines.
- [Algorithms](docs/algorithms.md): preprocessing, elimination orders, nested dissection, FlowCutter, portfolio scheduling, and refinement.
- [Building](docs/building.md): C++20 compiler setup and building bindings from source.
- [Release notes](docs/releases.md): version history and migration notes.
- [Contributing](docs/CONTRIBUTING.md): local checks, code guidelines, and test layout.

## Citing

goatd has no accompanying paper, so cite the software:

```bibtex
@misc{goatd,
  author       = {Van den Broeck, Guy},
  title        = {goatd: Greatest Of All Tree Decompositions},
  year         = {2026},
  howpublished = {\url{https://github.com/Tractables/goatd}},
  note         = {Rust library and command-line solver, version 0.3.1}
}
```

## Licence

Apache-2.0. Vendored code and modifications are recorded in [docs/THIRD-PARTY.md](docs/THIRD-PARTY.md); [docs/ACKNOWLEDGEMENTS.md](docs/ACKNOWLEDGEMENTS.md) credits the papers and solvers behind the algorithms.

## Acknowledgements

This material is based upon work supported by the Defense Advanced Research Projects Agency (DARPA) under Agreement No. HR0011269E224.

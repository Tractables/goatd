# goatd for Python

<p align="center">
  <a href="https://github.com/Tractables/goatd"><img
     src="https://raw.githubusercontent.com/Tractables/goatd/main/docs/logo.png"
     alt="goatd logo" width="280"></a>
</p>

<p align="center">
  <a href="https://pypi.org/project/goatd/"><img
     src="https://img.shields.io/pypi/v/goatd.svg" alt="PyPI"></a>
  <a href="https://pypi.org/project/goatd/"><img
     src="https://img.shields.io/pypi/pyversions/goatd.svg" alt="Python versions"></a>
  <a href="https://github.com/Tractables/goatd/actions/workflows/wheels.yml"><img
     src="https://github.com/Tractables/goatd/actions/workflows/wheels.yml/badge.svg"
     alt="Wheels"></a>
  <a href="https://github.com/Tractables/goatd/blob/main/LICENSE"><img
     src="https://img.shields.io/badge/license-Apache--2.0-blue.svg"
     alt="License: Apache-2.0"></a>
</p>

Python bindings for [goatd](https://github.com/Tractables/goatd), built with
[PyO3](https://pyo3.rs) and [maturin](https://www.maturin.rs).

## Install

```sh
pip install goatd
```

Wheels cover CPython 3.10 and later on Linux x86-64, macOS arm64 and Windows
x64. Anywhere else, pip builds from the source distribution, which needs a
Rust toolchain and a C++20 compiler.

## Use

```python
import goatd

graph = goatd.Graph(4, [(0, 1), (1, 2), (2, 3), (3, 0), (0, 2)])
td = goatd.decompose(graph, budget_ms=100)

td.treewidth        # 2
td.total_bag_size   # sum of bag sizes
td.bag_mass         # log2(sum(2**len(bag)))
td.max_separator    # largest intersection of two adjacent bags
td.bags             # lists of graph vertices, one per bag
td.edges            # pairs of positions in td.bags
td.validate(graph)  # raises goatd.Error if td does not decompose graph
print(td.to_td())   # PACE .td text
```

## Options and formats

`decompose` takes the solver's knobs under the solver's names: `order` is one
of `minfill`, `mindegree`, `nested-dissection`, `flowcutter` and `portfolio`,
the default;
`seed` breaks ties; `ties="sample"` and `weights` control weighted sampling for
the two greedy orders; `steps` gives flowcutter a repeatable step budget in
place of a clock; `refine=True` re-cuts the result along FlowCutter separators,
except after a portfolio with a `budget_ms`, which ends on a FlowCutter
candidate of its own and refuses it. An argument the chosen order cannot act on raises `ValueError` naming both.
Budgets are milliseconds, so the name is `budget_ms` rather than the command
line's `--budget`. For the elimination orders and the portfolio `budget_ms` is
a soft budget and a hard cutoff at twice it ends the construction, so such a
call can take about `2 * budget_ms`, and `refine=True` gets its own
`budget_ms` on top of that.

`goatd.refine_with_flowcutter(td, graph, *, budget_ms=None)` re-cuts an
existing `TreeDecomposition` along FlowCutter separators without running a
full construction first. With `budget_ms` set, the pass is bounded and skips
subgraphs over 100 000 vertices; without one, it runs to completion. It is
anytime and returns a decomposition no worse in `(treewidth, total_bag_size)`.

`goatd.Graph.from_gr` and `TreeDecomposition.from_td` read the PACE formats;
`to_gr` and `to_td` write them.

goatd is single-threaded. The interpreter lock is released for the whole of a
solve, so a caller can decompose several graphs at once from Python threads.

## Building from source

The extension builds the goatd sources in the repository, so it needs a Rust
toolchain, a C++20 compiler for the vendored FlowCutter, and maturin.

The two notice files are copied in from the repository root first, since
`pyproject.toml` cannot reference files above its own directory:

```sh
mkdir -p bindings/python/notices
cp LICENSE docs/THIRD-PARTY.md bindings/python/notices/
pip install maturin
maturin build --release --manifest-path bindings/python/Cargo.toml
```

`maturin develop` installs the extension into the active virtualenv for
`pytest bindings/python/tests`.

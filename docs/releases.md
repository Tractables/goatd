# Release notes

## 0.3.1

Nothing is removed or renamed; code written for 0.3.0 builds unchanged.

### Additions

- `elimination::trace` runs one order on the whole graph, with no reductions
  and no split into components, and returns the elimination order, each
  vertex's neighbours when it was eliminated, and a decomposition with one
  bag per vertex. A caller that builds its own tree from an elimination no
  longer needs its own min-fill.
- `Order::MinFillWeighted { ranks, weights }`: min-fill where a missing edge
  between two vertices costs the product of their weights.
- The `deadline` module is public: `WallGuard` sets a wall-clock cutoff for
  the searches inside it, and `wall_cutoff` reads the one in force. The
  native FlowCutter now stops at it too, also when the work meter is armed.

### Changes and fixes

- An elimination with a width bound checks a vertex's bag against the bound
  before eliminating it, so a run that exceeds the bound no longer first adds
  the fill around a high-degree vertex. Results are unchanged; peak memory on
  graphs with very high-degree vertices drops by up to an order of magnitude.
- `Order::MinFillRanked` eliminates a final clique in rank order, so a ranked
  order follows the ranks to the end. Widths are unchanged; the order of the
  last vertices can differ from 0.3.0.
- `CXX` and `CXX_<target>` now choose the C++ compiler for the vendored
  FlowCutter on Linux, as for any crate built with `cc`; `GOATD_CXX` still
  takes precedence. GCC 11 and Clang 14 are the oldest supported.
- The command-line binaries are built with thin link-time optimisation and
  one codegen unit: the same decompositions, about 2% faster overall and up
  to 7% faster for nested dissection.

## 0.3.0

### Migrating from 0.2.1

The CLI, Python `decompose` and C `goatd_options_default` now select
`portfolio`. Request `minfill` explicitly, or `GOATD_ORDER_MIN_FILL` in C,
to retain the previous default. With no budget, the portfolio uses its finite,
count-bounded schedule.

Replace `TreeDecomposition::shape` with `bag_mass` and `max_separator`.
Invalid or inert options now return errors naming the option and the orders that accept it.
Seeded output is consistent across 32-bit and 64-bit targets, but may differ
from 0.2.1.

### Additions and fixes

- `Order::MinFillRanked`, `Order::Ranked` and `Prepared::unreduced` support
  caller-selected vertex ordering.
- Prepared width bounds cover reductions and deadline completion; standalone
  merge fallback uses only its remaining budget.
- Polishing sessions keep wall deadlines separate from construction-work
  deadlines.
- Fix elimination bookkeeping, stop reporting and refinement dispatch.
- Browser input uses heap storage for large graphs, validates unsigned
  settings and reports module-load failures.
- Release builds check version consistency across crates and citation metadata.

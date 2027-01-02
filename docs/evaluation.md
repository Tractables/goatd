# Evaluation and solver comparison

The [interactive solver comparison](https://tractables.github.io/goatd/comparison/) benchmarks goatd against seven public tree-decomposition solvers and four general-purpose graph libraries on real-world graphs derived from model counting benchmarks. Every solver gets the same 10-second wall-clock limit on one CPU and every output is checked by the same validator.

## Headline results (9,413 selected graphs)

All eight solvers run on the same 9,413 hard component graphs (where a pinned NetworkX min-degree run does not already return a width below 30), with a 10-second wall budget per graph:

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

Across all eight solvers, 9,360 of the 9,413 graphs receive at least one valid nontrivial decomposition within 10 seconds and 8 GiB RAM, and goatd solves all 9,360 of them. On the remaining 53 graphs, none of the eight solvers finishes with a nontrivial decomposition.

goatd is strictly narrower than all seven other solvers combined on 8,418 graphs (89.4%). Among the other solvers, Tamaki PACE 2017 is uniquely narrowest on 35 graphs, FlowCutter PACE 2017 on 26, HTD on 23, Jdrasil on 6, Arboretum on 1, and NetworkX min-degree and min-fill on 0. Even when goatd is not first, its gap is small: it lands within +1 of the best observed width on 99.0% of graphs (9,320) and within +4 on 99.2% (9,336), compared with 61.5% within +4 for runner-up HTD and 46.3% for Jdrasil.

## Head-to-head against each baseline

Direct per-graph comparison of goatd against each individual solver on the 9,413 selected graphs:

| Baseline | goatd narrower | Tied | goatd wider | Solved only by goatd | Solved only by baseline |
| --- | ---: | ---: | ---: | ---: | ---: |
| HTD (`--strategy challenge`) | 8,551 | 623 | 29 | 157 | 0 |
| Jdrasil heuristic | 8,693 | 391 | 11 | 265 | 0 |
| FlowCutter PACE 2017 | 8,935 | 151 | 29 | 245 | 0 |
| Tamaki PACE 2017 | 7,934 | 271 | 35 | 1,120 | 0 |
| NetworkX min-degree | 8,883 | 116 | 0 | 361 | 0 |
| NetworkX min-fill | 8,235 | 44 | 0 | 1,081 | 0 |
| Arboretum heuristic | 5,522 | 26 | 1 | 3,811 | 0 |

## General-purpose library baselines

The comparison page also runs triangulation routines shipped inside four general-purpose graph and probabilistic-inference libraries under the same 10-second limit, scored against the best observed width in the eight-solver table above:

| Library routine | Nontrivial | Matches best | Within +1 | Within +4 |
| --- | ---: | ---: | ---: | ---: |
| igraph maximum cardinality search (`0.11.8`) | 8,954 (95.1%) | 1 (0.0%) | 1 (0.0%) | 1 (0.0%) |
| pyAgrum default triangulation (`3.1.1`) | 8,934 (94.9%) | 99 (1.1%) | 120 (1.3%) | 219 (2.3%) |
| NetworkX junction tree (`3.4.2`) | 2,191 (23.3%) | 48 (0.5%) | 191 (2.0%) | 692 (7.4%) |
| pgmpy triangulation H6 (`1.1.2`) | 12 (0.1%) | 5 (0.1%) | 5 (0.1%) | 6 (0.1%) |

These four routines sit in a separate table rather than joining the eight-solver reference field because none of them is anytime: if a call hits the 10-second limit, it times out with no output. Across all 9,413 selected graphs, a library routine is strictly narrower than every solver in the main table on 4 graphs (all four from NetworkX junction tree, which would move goatd's exact-best count from 9,267 to 9,263).

## Corpus and selection filter

The graphs come from preprocessed CNF formulas in [Tractables/cnfs](https://github.com/Tractables/cnfs) (Model Counting Competition tracks and real-world counting collections). Each connected component produces a primal graph (variables connected when they share a clause) and an incidence graph (bipartite variable-clause graph), yielding 17,044 distinct component graph views in total.

127 tree components (`|E| = |V| - 1`, exact width 1) are omitted by default, leaving 16,917 non-tree graphs. The default filter excludes a graph only when the pinned deterministic NetworkX min-degree run returns a counted width below 30; graphs where NetworkX min-degree times out, fails, or produces a trivial one-bag result stay in the set. That filter leaves 9,413 selected graphs (4,736 primal and 4,677 incidence), ranging up to 36.4 million vertices and 514.6 million edges. Because the filter depends only on the pinned min-degree baseline, adding or updating any solver never changes the graph set.

On the [comparison page](https://tractables.github.io/goatd/comparison/), setting "Minimum min-degree width" to "No minimum" shows all 16,917 non-tree graphs, and the controls filter by collection, primal or incidence kind, or instance name.

## Protocol and solver configurations

| Parameter | Value |
| --- | --- |
| Wall-clock limit | 10.0 s (`SIGTERM` at 10.0 s, `SIGKILL` at 11.0 s) |
| CPU and memory | 1 pinned CPU, 8,192 MiB address-space limit |
| Seed | 0 |
| Output handling | Written directly to a file (validated as written even after `SIGTERM`) |

Anytime solvers use the 1-second flush window between `SIGTERM` and `SIGKILL` to write their best decomposition found so far. FlowCutter, HTD, Jdrasil, and Tamaki all use that grace period routinely. goatd is invoked with a 4,750 ms soft budget and stops itself at its 9,500 ms hard cutoff before `SIGTERM` arrives.

Every baseline runs the setting its own documentation recommends for narrowest width in fixed time. In particular, HTD runs `htd_main --seed 0 --input gr --opt width --iterations 0 --strategy challenge` (iterative improvement for the full 10 seconds rather than its fast single-pass default), and Tamaki PACE 2017 runs with `-Xms128m -Xmx4g -Xss128m`. Exact upstream commits and versions are shown under each solver name on the comparison page.

Every returned decomposition passes the same validator checking bag contents, acyclicity, vertex and edge coverage, and the running intersection property. A result counts only if it validates, contains more than one bag, and has width strictly below the one-bag bound `|V| - 1`.

## Metric definitions and scope limits

| Metric | Meaning |
| --- | --- |
| Nontrivial | Selected graphs with a validated decomposition of width strictly below `|V| - 1`. |
| Exact best | Selected graphs matching the smallest counted width among the eight displayed solvers (ties count for every tied solver; empirical at 10 s, not a proven optimum). |
| Within +1 / +4 | Selected graphs whose counted width is at most 1 (or 4) above the best observed width. Missing, timed-out, invalid, or trivial outputs do not count. |
| Quality-coverage curve | Count of selected graphs solved within excess `Δ = 0, 1, 2, 4, 8` of the best observed width. |

All benchmark graphs come from preprocessed CNF formulas (primal and incidence structures rather than arbitrary synthetic graph families), and every measurement is single-threaded at a fixed 10-second wall limit.

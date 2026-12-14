//! Property sweep over small random graphs: every public construction and
//! improvement must return a valid decomposition, never narrower than the exact
//! treewidth, and the PACE readers must round-trip what the writers produce.

#![allow(dead_code)]

use std::time::{Duration, Instant};

use goatd::decomposition::{
    decompose_by_merging, minimalize_triangulation, refine_with_flowcutter, vertex_rebuild,
};
use goatd::elimination::{Order, RunConfig, TraceOutcome, decompose, trace};
use goatd::flowcutter::{self, Budget};
use goatd::partition::{
    GraphBisectionConfig, Hypergraph, HypergraphBisectionConfig, multilevel_graph_bisect,
    multilevel_hypergraph_bisect,
};
use goatd::portfolio::decompose_standard;
use goatd::{Graph, TreeDecomposition};

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

pub fn random_graph(rng: &mut Rng, max_n: u64) -> Graph {
    let n = rng.below(max_n + 1) as u32;
    let shape = rng.below(6);
    let mut edges = Vec::new();
    match shape {
        0 => {
            for u in 0..n {
                for v in u + 1..n {
                    edges.push((u, v));
                }
            }
        }
        1 => {
            for v in 1..n {
                edges.push((0, v));
            }
        }
        2 => {
            // Bipartite, the input the portfolio's bipartite lift works on.
            let left = n / 3;
            let p = rng.below(100);
            for u in 0..left {
                for v in left..n {
                    if rng.below(100) < p {
                        edges.push((u, v));
                    }
                }
            }
        }
        3 => {
            let width = 1 + rng.below(4) as u32;
            for v in 0..n {
                if v % width + 1 < width && v + 1 < n {
                    edges.push((v, v + 1));
                }
                if v + width < n {
                    edges.push((v, v + width));
                }
            }
        }
        _ => {
            let p = rng.below(100);
            for u in 0..n {
                for v in u + 1..n {
                    if rng.below(100) < p {
                        edges.push((u, v));
                    }
                }
            }
        }
    }
    Graph::new(n, edges)
}

/// Exact treewidth by the subset recurrence of Bodlaender et al.
pub fn exact_treewidth(graph: &Graph) -> u32 {
    let n = graph.num_vertices() as usize;
    if n == 0 {
        return 0;
    }
    let mut adj = vec![0u32; n];
    for &(u, v) in graph.edges() {
        adj[u as usize] |= 1 << v;
        adj[v as usize] |= 1 << u;
    }
    // q(s, v): vertices outside s and v reachable from v through s.
    let q = |s: u32, v: usize| -> u32 {
        let mut reached = 1u32 << v;
        let mut frontier = 1u32 << v;
        loop {
            let mut next = 0u32;
            for (w, &row) in adj.iter().enumerate() {
                if frontier & (1 << w) != 0 {
                    next |= row;
                }
            }
            let through = next & s & !reached;
            reached |= next & s;
            if through == 0 {
                break;
            }
            frontier = through;
        }
        let mut out = 0u32;
        for (w, &row) in adj.iter().enumerate() {
            if reached & (1 << w) != 0 || w == v {
                out |= row;
            }
        }
        (out & !s & !(1 << v)).count_ones()
    };
    let full = (1u32 << n) - 1;
    let mut tw = vec![u32::MAX; 1 << n];
    tw[0] = 0;
    for s in 1..=full {
        let mut best = u32::MAX;
        for v in 0..n {
            if s & (1 << v) != 0 {
                let rest = s & !(1 << v);
                best = best.min(tw[rest as usize].max(q(rest, v)));
            }
        }
        tw[s as usize] = best;
    }
    tw[full as usize]
}

pub fn check(label: &str, graph: &Graph, td: &TreeDecomposition, exact: u32) {
    if let Err(error) = td.validate(graph) {
        panic!(
            "{label}: invalid decomposition of {}: {error}",
            graph.to_gr()
        );
    }
    assert!(
        td.treewidth() >= exact,
        "{label}: width {} below the exact treewidth {exact} of {}",
        td.treewidth(),
        graph.to_gr()
    );
    let text = td.to_td();
    let back = TreeDecomposition::from_td(&text)
        .unwrap_or_else(|error| panic!("{label}: own .td does not parse: {error}\n{text}"));
    back.validate(graph)
        .unwrap_or_else(|error| panic!("{label}: re-read .td invalid: {error}\n{text}"));
}

/// Run every public construction on `rounds` random graphs from `seed`.
pub fn sweep(seed: u64, rounds: usize, max_n: u64) {
    let mut rng = Rng(seed);
    for round in 0..rounds {
        let graph = random_graph(&mut rng, max_n);
        let n = graph.num_vertices() as usize;
        // Above 14 vertices the exact width is not computed; 0 checks nothing.
        let exact = if n <= 14 { exact_treewidth(&graph) } else { 0 };
        let seed = rng.below(1000);
        let back = Graph::from_gr(&graph.to_gr()).expect("own .gr parses");
        assert_eq!(back, graph, "round {round}: .gr round trip");

        let weights: Vec<u32> = (0..n).map(|_| rng.below(5) as u32).collect();
        let ranks: Vec<u32> = (0..n as u32).rev().collect();
        let vweights: Vec<u64> = (0..n).map(|_| 1 + rng.below(4)).collect();
        let orders = [
            Order::MinFill,
            Order::MinFillRanked { ranks: &ranks },
            Order::MinFillWeighted {
                ranks: &ranks,
                weights: &vweights,
            },
            Order::Ranked { ranks: &ranks },
            Order::RelativeFill,
            Order::MinDegree,
            Order::NestedDissection,
            Order::MinimalTriangulation,
            Order::MaximumCardinality,
            Order::MinFillSampled { weights: &weights },
            Order::MinDegreeSampled { weights: &weights },
            Order::FillDegreeSampled {
                weights: &weights,
                degree_coefficient: -3,
            },
            Order::FillDegreeSampled {
                weights: &weights,
                degree_coefficient: 6,
            },
        ];
        let mut first = None;
        for order in orders {
            let label = format!("round {round} {order:?}");
            let td = decompose(&graph, order, seed, None)
                .unwrap_or_else(|error| panic!("{label}: {error}"));
            check(&label, &graph, &td, exact);
            let tight = decompose(&graph, order, seed, Some(Duration::from_nanos(1)))
                .unwrap_or_else(|error| panic!("{label} 1ns: {error}"));
            check(&format!("{label} 1ns"), &graph, &tight, exact);
            match trace(&graph, order, seed, RunConfig::default()) {
                Ok(TraceOutcome::Completed(t) | TraceOutcome::CompletedAtDeadline(_, t)) => {
                    let td = t
                        .decomposition(&graph)
                        .unwrap_or_else(|error| panic!("{label} trace: {error}"));
                    check(&format!("{label} trace"), &graph, &td, exact);
                }
                Ok(other) => panic!("{label}: unbounded trace ended {other:?}"),
                Err(error) => panic!("{label} trace: {error}"),
            }
            for bound in [0u32, 1, 2] {
                let config = RunConfig::default().with_width_bound(Some(bound));
                if let Ok(TraceOutcome::Completed(t) | TraceOutcome::CompletedAtDeadline(_, t)) =
                    trace(&graph, order, seed, config)
                {
                    let td = t.decomposition(&graph).expect("bounded trace");
                    check(&format!("{label} bound {bound}"), &graph, &td, exact);
                    assert!(
                        td.treewidth() <= bound,
                        "{label}: bound {bound} completed at width {}",
                        td.treewidth()
                    );
                }
            }
            first.get_or_insert(td);
        }
        let start = first.expect("min-fill ran");

        let label = format!("round {round} flowcutter");
        // A set stop flag abandons a FlowCutter build that has nothing yet, by
        // design of the vendored backend; that is the one error allowed here.
        let stopped = goatd::stop_flag().load(std::sync::atomic::Ordering::Relaxed);
        match flowcutter::decompose(&graph, Budget::steps(200, 3)) {
            Ok(td) => check(&label, &graph, &td, exact),
            Err(goatd::Error::NoDecomposition) if stopped && n > 0 => {}
            Err(error) => panic!("{label}: {error}"),
        }

        let label = format!("round {round} merge loop");
        let td = decompose_by_merging(&graph, seed, Some(Duration::from_millis(20)))
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        check(&label, &graph, &td, exact);

        let portfolio_budget = match round % 50 {
            0 => Some(None),
            1 | 11 | 21 | 31 | 41 => Some(Some(Duration::from_millis(300))),
            r if r % 4 == 0 => Some(Some(Duration::from_millis(5))),
            _ => None,
        };
        if let Some(budget) = portfolio_budget {
            let label = format!("round {round} portfolio {budget:?}");
            let td = decompose_standard(&graph, seed, budget)
                .unwrap_or_else(|error| panic!("{label}: {error}"));
            check(&label, &graph, &td, exact);
        }

        let label = format!("round {round} minimalize");
        let td = minimalize_triangulation(start.clone(), &graph, None)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        check(&label, &graph, &td, exact);
        assert!(td.treewidth() <= start.treewidth(), "{label}: wider");

        let label = format!("round {round} vertex rebuild");
        let (td, _) =
            vertex_rebuild::improve(&graph, &start, Instant::now() + Duration::from_millis(20))
                .unwrap_or_else(|error| panic!("{label}: {error}"));
        check(&label, &graph, &td, exact);
        assert!(td.treewidth() <= start.treewidth(), "{label}: wider");

        let label = format!("round {round} refine");
        let td = refine_with_flowcutter(start.clone(), &graph, Some(Duration::from_millis(20)))
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        check(&label, &graph, &td, exact);
        assert!(td.treewidth() <= start.treewidth(), "{label}: wider");

        let label = format!("round {round} project");
        let keep: Vec<u32> = (0..n as u32).filter(|_| rng.below(2) == 0).collect();
        let projection = start
            .project(&keep)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        let induced = graph.induced_subgraph(&keep).expect("induced");
        projection
            .decomposition()
            .validate(&induced)
            .unwrap_or_else(|error| panic!("{label}: {error}"));

        let imbalance: f64 = [0.0, 0.03, 0.1, 0.5][rng.below(4) as usize];
        // ceil((0.5 + imbalance) * n) in integers: imbalance is a whole number
        // of thousandths.
        let cap = (n * (500 + (imbalance * 1000.0).round() as usize)).div_ceil(1000);
        let label = format!("round {round} bisect {imbalance}");
        let bisection = multilevel_graph_bisect(&graph, GraphBisectionConfig::new(imbalance, seed))
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        check_bisection(&label, bisection.parts(), n, cap, &graph);

        let label = format!("round {round} hypergraph bisect {imbalance}");
        let mut hyperedges: Vec<Vec<u32>> =
            graph.edges().iter().map(|&(u, v)| vec![u, v]).collect();
        for _ in 0..rng.below(4) {
            let pins: Vec<u32> = (0..n as u32).filter(|_| rng.below(3) == 0).collect();
            if !pins.is_empty() {
                hyperedges.push(pins);
            }
        }
        let hypergraph = Hypergraph::new(n as u32, &hyperedges, None)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        let bisection = multilevel_hypergraph_bisect(
            &hypergraph,
            HypergraphBisectionConfig::new(imbalance, seed),
        )
        .unwrap_or_else(|error| panic!("{label}: {error}"));
        check_bisection(&label, bisection.parts(), n, cap, &graph);
    }
}

fn check_bisection(label: &str, parts: &[u8], n: usize, cap: usize, graph: &Graph) {
    assert_eq!(parts.len(), n, "{label}: parts length");
    assert!(parts.iter().all(|&p| p < 2), "{label}: part ids {parts:?}");
    let ones = parts.iter().filter(|&&p| p == 1).count();
    assert!(
        ones <= cap && n - ones <= cap,
        "{label}: sides {} and {ones} over the cap {cap} on {}",
        n - ones,
        graph.to_gr()
    );
}

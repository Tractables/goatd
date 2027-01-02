//! Parses argv into a validated [`Args`] value (including a ready
//! [`PortfolioConfig`]), rejecting inert or conflicting flags with a typed
//! [`CliError`] naming the offending flag and order.
//!
//! Hides raw flag storage, stage-gate table validation, and [`USAGE`] text
//! behind [`parse_args`] and [`CliError`].

use std::time::Duration;

use goatd::embedding::MAX_DIM;
use goatd::portfolio::{
    DEFAULT_HEDGE_DIMS, Hedge, HedgeSeries, MAX_HEDGE_PASSES, PortfolioConfig, SamplingPatience,
};

pub(super) const USAGE: &str = "\
usage: goatd <graph.gr | -> [options]

Reads a PACE .gr graph (- for stdin) and writes a PACE .td tree
decomposition to stdout, or to --out.

options:
  --out <file.td>       write the decomposition here instead of stdout
  --order <name>        which construction runs (default: portfolio)
                          minfill             greedy min-fill order
                          mindegree           greedy min-degree order
                          nested-dissection   multilevel nested dissection
                          flowcutter          the FlowCutter solver (default
                                              budget 200 ms, 150 ms patience)
                          merge-loop          independent decompositions built,
                                              improved and merged into one
                                              list of bags, searched for the
                                              narrowest tree it admits
                          portfolio           several orders under one budget,
                                              keeping the narrowest
  --seed <n>            tie-breaking seed for every order but flowcutter
                        (default: 0)
  --ties sample         minfill / mindegree only: break ties by weighted
                        sampling from the whole tie set instead of by salt
  --weights <file>      with --ties sample: one integer per vertex, one per
                        line; a smaller weight is eliminated earlier
                        (default: every vertex weighs the same)
  --budget <ms>         wall-clock budget: the elimination orders' soft
                        deadline, flowcutter's run time, merge-loop's hard
                        deadline, the portfolio's soft deadline and the length
                        of its trailing FlowCutter slot, and the refinement's
                        deadline. Each is its own deadline, so --refine can
                        spend it twice
  --hard-budget <ms>    portfolio only: hard wall-clock cutoff; defaults to
                        twice --budget
  --hedge-dims <list>   portfolio only: run the hedge's weighted stage once per
                        dimension of a comma-separated list, in the order
                        given, each on a ranking from its own placement, such
                        as 1,2,3, in place of the default 3,1,2,4,8,5,6,7.
                        Dimensions run 1 to 8 and no dimension repeats. The
                        restarts stay plain and the incumbent width bounds the
                        stages that follow. Not with --hedge-random or
                        --no-hedge
  --hedge-random <k>    portfolio only: k weighted stages on random weights
                        instead, the control for --hedge-dims. Each stage draws
                        from a seed of its own, --seed + 6151 + i * 104729 for
                        stage i. Same restrictions as --hedge-dims
  --hedge-reserve <f>   portfolio only: the share of the budget left after the
                        plain pass the hedge's weighted stages may spend
                        between them, 0 < f <= 1 (default 0.5). The rest is
                        kept for the ordinary restarts: a stage costs about
                        what the plain pass cost, and the portfolio runs one
                        more only while that fits. The first stage runs on any
                        budget, so this needs a series of two or more stages —
                        the default one, or --hedge-dims or --hedge-random
                        asking for that many. The share is a share of a
                        deadline, so it needs --budget
  --mcs-up-to <n>       portfolio only: run the maximum cardinality search
                        candidate while the preprocessed residual has at most n
                        vertices, in place of the built-in gate. The search
                        numbers the residual by numbered-neighbour count and the
                        candidate eliminates along that numbering reversed; it
                        is one deterministic candidate, and it costs a scan of
                        the unnumbered vertices per vertex, which is what the
                        gate bounds
  --no-mcs              portfolio only: run no maximum cardinality search
                        candidate
  --mcsm-up-to <n>      portfolio only: run the MCS-M candidate while the
                        preprocessed residual has at most n vertices, in place
                        of the built-in gate. MCS-M eliminates along a minimal
                        triangulation of the residual; it is one deterministic
                        candidate, and it costs a traversal of the residual per
                        vertex, which is what the gate bounds
  --no-mcsm             portfolio only: run no MCS-M candidate
  --drop-fill-up-to <n> portfolio only: rebuild the winner on a minimal
                        triangulation of the same graph, dropping the fill edges
                        its bags do not need, on graphs of at most n vertices,
                        in place of the built-in gate. The pass never widens,
                        and it runs only while what it is projected to cost
                        fits in what is left of the hard budget, so a wide n
                        costs memory rather than time
  --no-drop-fill        portfolio only: leave the winner's fill edges alone
  --recombine-up-to <n> portfolio only: after the candidates, search the bags
                        of all of them for the narrowest decomposition built out
                        of them, on graphs of at most n vertices, in place of
                        the built-in gate. The stage takes what its search is
                        estimated to cost off the end of the hard window, so it
                        needs --budget, and it costs a pass over the graph per
                        bag it pooled, which is what the gate bounds
  --no-recombine        portfolio only: return the best single candidate. The
                        stage runs only under --budget, so this needs one too
  --merge-up-to <n>     portfolio only: after the recombination stage, build a
                        decomposition independently of everything the run has,
                        improve it until it is no wider, and search the two
                        lists of bags together, on graphs of at most n
                        vertices, in place of the built-in gate. Like the
                        recombination stage it takes its share off the end of
                        the hard window, so it needs --budget
  --no-merge            portfolio only: merge no independent decomposition into
                        the run's answer. The stage runs only under --budget,
                        so this needs one too
  --local-merge-up-to <n>
                        portfolio only: after the merge loop, re-triangulate the
                        piece of the graph a bag of the answer and a bag of
                        another decomposition the run built leave between them,
                        and search the pooled bags together with the cliques
                        that come back, on graphs of at most n vertices, in
                        place of the built-in gate. Like the recombination
                        stage it takes its share off the end of the hard
                        window, so it needs --budget
  --no-local-merge      portfolio only: re-triangulate between no two of the
                        decompositions the run built. The stage runs only under
                        --budget, so this needs one too
  --no-hedge            portfolio only: run every candidate once, on uniform
                        weights, instead of repeating the candidates that read
                        weights on a ranking the portfolio computes itself
  --no-bipartite-lift   portfolio only: do not decompose the projection onto
                        one side of a bipartite graph and put the other side
                        back, which the budgeted portfolio otherwise tries
                        before its elimination orders. Only a budgeted run has
                        the stage, so this needs --budget
  --bipartite-lift-rate R
                        portfolio only: how much work the bipartite lift may do
                        per millisecond of the share it takes, in edges of the
                        input plus edges of the projection it would build
                        (default 150). Above the rate the stage does not run and
                        the time stays with the rest of the schedule. Only a
                        budgeted run has the stage, so this needs --budget
  --capped-restarts     portfolio only: stop the ordinary restarts at their
                        count instead of drawing seeds until the restart
                        deadline, which is the hard cutoff less the reserve
                        kept for the trailing FlowCutter candidate. Needs
                        --budget: with no deadline the count is what stops
                        them anyway
  --sample-band <eps>   portfolio only: the ordinary restarts draw from every
                        vertex whose elimination adds at most eps fill edges
                        more than the best. 0 draws only from the vertices
                        tied at the minimum; the library's own band is the
                        default. The other candidates keep their exact
                        minimum
  --sample-band-alternate
                        portfolio only: alternate the ordinary restarts
                        between the exact minimum and --sample-band, an even
                        restart drawing from the minimum and an odd one from
                        the band. Refused with --sample-band 0, which is the
                        exact minimum
  --sampling-patience <n>
                        portfolio only: the ordinary restarts stop once n of
                        them have run and the last one that improved the best
                        decomposition is in the first half of them, and the
                        trailing flowcutter candidate stops after half its
                        window without improving. n is capped at half the
                        restarts the schedule draws. Off by default, and it
                        costs width
  --no-sampling-patience
                        portfolio only: the default, run every ordinary
                        restart the count or the deadline allows and let the
                        trailing candidate run its window out
  --expensive-orders-up-to <n>
                        portfolio only: the largest residual, in vertices left
                        after preprocessing, that still runs min-fill (default
                        300000). At or below 10000 vertices the whole schedule
                        runs. Above 10000 and at or below this, the portfolio
                        times its first candidate to estimate a min-fill pass:
                        the whole schedule still runs while the time --budget
                        has left holds 15 estimated passes; otherwise a paced
                        schedule runs where min-fill stops at half the time
                        the restart deadline has left when it starts, so the
                        restarts keep a share of it; nested dissection, the
                        diverse pass and the hedge stay off; and the restarts
                        follow min-fill if the initial min-fill finished and
                        min-degree if it did not. Above this the paced
                        schedule runs where the time --budget has left holds
                        two estimated passes, and otherwise only the
                        min-degree candidates run
  --trace               portfolio only: write one line per candidate and one
                        for the winner to stderr as they complete
  --steps <n>           flowcutter only: a step budget in place of a clock,
                        for a run that repeats exactly
  --refine              re-cut the decomposition along FlowCutter separators
                        before writing it. Not with --order portfolio and
                        --budget, whose trailing candidate is FlowCutter
                        already
  -h, --help            this text
";

/// Why command-line parsing did not produce an [`Args`] value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CliError {
    /// `-h` or `--help` requested usage text on stdout (exit code 0).
    Help,
    /// Invalid, missing, conflicting, or inert CLI flag (exit code 2).
    Usage(String),
}

fn usage(msg: impl Into<String>) -> CliError {
    CliError::Usage(msg.into())
}

/// Which construction `--order` named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Method {
    MinFill,
    MinDegree,
    NestedDissection,
    FlowCutter,
    MergeLoop,
    Portfolio,
}

impl Method {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "minfill" => Method::MinFill,
            "mindegree" => Method::MinDegree,
            "nested-dissection" => Method::NestedDissection,
            "flowcutter" => Method::FlowCutter,
            "merge-loop" => Method::MergeLoop,
            "portfolio" => Method::Portfolio,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Method::MinFill => "minfill",
            Method::MinDegree => "mindegree",
            Method::NestedDissection => "nested-dissection",
            Method::FlowCutter => "flowcutter",
            Method::MergeLoop => "merge-loop",
            Method::Portfolio => "portfolio",
        }
    }
}

/// The command line, parsed and checked for flags that the chosen order
/// cannot act on.
#[derive(Debug)]
pub(super) struct Args {
    pub(super) input: String,
    pub(super) out: Option<String>,
    pub(super) order: Method,
    pub(super) seed: Option<u64>,
    pub(super) sample: bool,
    pub(super) weights: Option<String>,
    pub(super) budget: Option<Duration>,
    pub(super) steps: Option<u64>,
    pub(super) trace: bool,
    pub(super) refine: bool,
    /// Built whatever the order is. Every portfolio flag is refused under the
    /// other constructions, so there this is the default nothing reads.
    pub(super) portfolio: PortfolioConfig,
}

/// Parsed values for one `--<stage>-up-to <n>` / `--no-<stage>` flag pair.
#[derive(Clone, Copy, Default)]
struct StageGateFlag {
    up_to: Option<u32>,
    off: bool,
}

/// Static descriptor for one portfolio stage-gate flag pair, driving argument
/// parsing, portfolio-only gating, conflict checks, budget checks, and
/// [`PortfolioConfig`] construction from a single source of truth.
pub(super) struct StageGateSpec {
    pub(super) up_to_flag: &'static str,
    pub(super) off_flag: &'static str,
    pub(super) stage_name: &'static str,
    pub(super) budget_window: Option<&'static str>,
    apply_up_to: fn(PortfolioConfig, u32) -> PortfolioConfig,
    apply_off: fn(PortfolioConfig) -> PortfolioConfig,
}

pub(super) const STAGE_GATE_SPECS: [StageGateSpec; 6] = [
    StageGateSpec {
        up_to_flag: "--mcs-up-to",
        off_flag: "--no-mcs",
        stage_name: "maximum cardinality search candidate",
        budget_window: None,
        apply_up_to: PortfolioConfig::with_maximum_cardinality,
        apply_off: PortfolioConfig::without_maximum_cardinality,
    },
    StageGateSpec {
        up_to_flag: "--mcsm-up-to",
        off_flag: "--no-mcsm",
        stage_name: "MCS-M candidate",
        budget_window: None,
        apply_up_to: PortfolioConfig::with_minimal_triangulation,
        apply_off: PortfolioConfig::without_minimal_triangulation,
    },
    StageGateSpec {
        up_to_flag: "--drop-fill-up-to",
        off_flag: "--no-drop-fill",
        stage_name: "fill-dropping pass",
        budget_window: None,
        apply_up_to: PortfolioConfig::with_triangulation_refinement,
        apply_off: PortfolioConfig::without_triangulation_refinement,
    },
    StageGateSpec {
        up_to_flag: "--recombine-up-to",
        off_flag: "--no-recombine",
        stage_name: "recombination stage",
        budget_window: Some("hard window"),
        apply_up_to: PortfolioConfig::with_recombination,
        apply_off: PortfolioConfig::without_recombination,
    },
    StageGateSpec {
        up_to_flag: "--merge-up-to",
        off_flag: "--no-merge",
        stage_name: "merge loop",
        budget_window: Some("hard window"),
        apply_up_to: PortfolioConfig::with_merge_loop,
        apply_off: PortfolioConfig::without_merge_loop,
    },
    StageGateSpec {
        up_to_flag: "--local-merge-up-to",
        off_flag: "--no-local-merge",
        stage_name: "local re-triangulation stage",
        budget_window: Some("hard window"),
        apply_up_to: PortfolioConfig::with_local_merge,
        apply_off: PortfolioConfig::without_local_merge,
    },
];

fn find_stage_gate(arg: &str) -> Option<(usize, bool)> {
    for (index, spec) in STAGE_GATE_SPECS.iter().enumerate() {
        if arg == spec.up_to_flag {
            return Some((index, false));
        }
        if arg == spec.off_flag {
            return Some((index, true));
        }
    }
    None
}

/// Read a comma-separated dimension list such as `1,2,3`: dimensions in
/// `1..=MAX_DIM`, none of them repeated, which holds the list to
/// [`MAX_HEDGE_PASSES`] entries.
fn parse_hedge_dims(text: &str) -> Result<Vec<usize>, CliError> {
    let mut dims = Vec::new();
    for field in text.split(',') {
        let dim: usize = field.trim().parse().map_err(|_| {
            usage(format!(
                "--hedge-dims wants dimensions in 1..={MAX_DIM} separated by commas, not {text:?}"
            ))
        })?;
        if dim == 0 || dim > MAX_DIM {
            return Err(usage(format!(
                "--hedge-dims wants dimensions in 1..={MAX_DIM}"
            )));
        }
        if dims.contains(&dim) {
            return Err(usage(format!(
                "--hedge-dims runs dimension {dim} twice, which is the same stage twice"
            )));
        }
        dims.push(dim);
    }
    Ok(dims)
}

#[derive(Default)]
struct RawArgs {
    input: Option<String>,
    out: Option<String>,
    order: Option<Method>,
    seed: Option<u64>,
    sample: bool,
    weights: Option<String>,
    budget: Option<Duration>,
    hard_budget: Option<Duration>,
    hedge_dims: Option<Vec<usize>>,
    hedge_random: Option<usize>,
    hedge_reserve: Option<f64>,
    stage_gates: [StageGateFlag; STAGE_GATE_SPECS.len()],
    no_hedge: bool,
    no_bipartite_lift: bool,
    bipartite_lift_rate: Option<f64>,
    capped_restarts: bool,
    sample_band: Option<u64>,
    sample_band_alternate: bool,
    sampling_patience: Option<u64>,
    no_sampling_patience: bool,
    expensive_orders_up_to: Option<usize>,
    trace: bool,
    steps: Option<u64>,
    refine: bool,
}

fn arg_value(argv: &[String], i: &mut usize, flag: &str) -> Result<String, CliError> {
    *i += 1;
    argv.get(*i)
        .cloned()
        .ok_or_else(|| usage(format!("{flag} needs a value")))
}

fn arg_number(argv: &[String], i: &mut usize, flag: &str) -> Result<u64, CliError> {
    let v = arg_value(argv, i, flag)?;
    v.parse()
        .map_err(|_| usage(format!("{flag} wants a non-negative integer, got {v:?}")))
}

fn arg_vertices(argv: &[String], i: &mut usize, flag: &str) -> Result<u32, CliError> {
    u32::try_from(arg_number(argv, i, flag)?)
        .map_err(|_| usage(format!("{flag} wants a vertex count in 0..={}", u32::MAX)))
}

impl RawArgs {
    fn parse(argv: &[String]) -> Result<Self, CliError> {
        let mut raw = Self::default();
        let mut i = 0;
        while i < argv.len() {
            let arg = argv[i].as_str();
            if let Some((slot, is_off)) = find_stage_gate(arg) {
                if is_off {
                    raw.stage_gates[slot].off = true;
                } else {
                    raw.stage_gates[slot].up_to = Some(arg_vertices(argv, &mut i, arg)?);
                }
                i += 1;
                continue;
            }
            match arg {
                "-h" | "--help" => return Err(CliError::Help),
                "--out" => raw.out = Some(arg_value(argv, &mut i, arg)?),
                "--order" => {
                    let name = arg_value(argv, &mut i, arg)?;
                    raw.order = Some(
                        Method::parse(&name)
                            .ok_or_else(|| usage(format!("unknown --order {name:?}")))?,
                    );
                }
                "--seed" => raw.seed = Some(arg_number(argv, &mut i, arg)?),
                "--ties" => {
                    let how = arg_value(argv, &mut i, arg)?;
                    if how != "sample" {
                        return Err(usage(format!("--ties takes only `sample`, got {how:?}")));
                    }
                    raw.sample = true;
                }
                "--weights" => raw.weights = Some(arg_value(argv, &mut i, arg)?),
                "--budget" => {
                    let milliseconds = arg_number(argv, &mut i, arg)?;
                    if milliseconds == 0 {
                        return Err(usage("--budget wants a positive millisecond count"));
                    }
                    raw.budget = Some(Duration::from_millis(milliseconds));
                }
                "--hard-budget" => {
                    let milliseconds = arg_number(argv, &mut i, arg)?;
                    if milliseconds == 0 {
                        return Err(usage("--hard-budget wants a positive millisecond count"));
                    }
                    raw.hard_budget = Some(Duration::from_millis(milliseconds));
                }
                "--hedge-dims" => {
                    let list = arg_value(argv, &mut i, arg)?;
                    raw.hedge_dims = Some(parse_hedge_dims(&list)?);
                }
                "--hedge-random" => {
                    let stages = arg_number(argv, &mut i, arg)?;
                    if stages == 0 || stages > MAX_HEDGE_PASSES as u64 {
                        return Err(usage(format!(
                            "--hedge-random wants a stage count in 1..={MAX_HEDGE_PASSES}"
                        )));
                    }
                    raw.hedge_random = Some(stages as usize);
                }
                "--hedge-reserve" => {
                    let text = arg_value(argv, &mut i, arg)?;
                    let fraction: f64 = text.parse().map_err(|_| {
                        usage(format!(
                            "--hedge-reserve wants a fraction in 0 < f <= 1, such as 0.5, not {text:?}"
                        ))
                    })?;
                    if !fraction.is_finite() || fraction <= 0.0 || fraction > 1.0 {
                        return Err(usage("--hedge-reserve wants a fraction in 0 < f <= 1"));
                    }
                    raw.hedge_reserve = Some(fraction);
                }
                "--no-hedge" => raw.no_hedge = true,
                "--no-bipartite-lift" => raw.no_bipartite_lift = true,
                "--bipartite-lift-rate" => {
                    let text = arg_value(argv, &mut i, arg)?;
                    let rate: f64 = text.parse().map_err(|_| {
                        usage(format!(
                            "--bipartite-lift-rate wants edges per millisecond above zero, \
                             such as 150, not {text:?}"
                        ))
                    })?;
                    if !rate.is_finite() || rate <= 0.0 {
                        return Err(usage(
                            "--bipartite-lift-rate wants edges per millisecond above zero",
                        ));
                    }
                    raw.bipartite_lift_rate = Some(rate);
                }
                "--capped-restarts" => raw.capped_restarts = true,
                "--sample-band" => raw.sample_band = Some(arg_number(argv, &mut i, arg)?),
                "--sample-band-alternate" => raw.sample_band_alternate = true,
                "--sampling-patience" => {
                    let restarts = arg_number(argv, &mut i, arg)?;
                    if restarts == 0 {
                        return Err(usage(
                            "--sampling-patience wants a positive restart floor; a floor of zero \
                             stops the restarts before the first one runs, and \
                             --no-sampling-patience is how the rule is turned off",
                        ));
                    }
                    raw.sampling_patience = Some(restarts);
                }
                "--no-sampling-patience" => raw.no_sampling_patience = true,
                "--expensive-orders-up-to" => {
                    raw.expensive_orders_up_to = Some(
                        usize::try_from(arg_number(argv, &mut i, arg)?).map_err(|_| {
                            usage(format!("{arg} wants a vertex count in 0..={}", usize::MAX))
                        })?,
                    );
                }
                "--trace" => raw.trace = true,
                "--steps" => {
                    let n = arg_number(argv, &mut i, arg)?;
                    if n == 0 {
                        return Err(usage("--steps wants a positive step count"));
                    }
                    raw.steps = Some(n);
                }
                "--refine" => raw.refine = true,
                _ if arg.starts_with('-') && arg != "-" => {
                    return Err(usage(format!("unknown option {arg:?}")));
                }
                _ => {
                    if raw.input.replace(arg.to_string()).is_some() {
                        return Err(usage("more than one input graph given"));
                    }
                }
            }
            i += 1;
        }
        Ok(raw)
    }

    fn validate_order_and_hedge(&self, order: Method) -> Result<(), CliError> {
        let greedy = matches!(order, Method::MinFill | Method::MinDegree);
        if self.sample {
            Self::require_order(order, "--ties sample", greedy, "minfill or mindegree")?;
        }
        if let Some(weights) = self.weights.as_deref() {
            Self::require_order(order, "--weights", greedy, "minfill or mindegree")?;
            if !self.sample {
                return Err(usage("--weights requires --ties sample"));
            }
            if self.input.as_deref() == Some("-") && weights == "-" {
                return Err(usage(
                    "input \"-\" and --weights - cannot both read from stdin; \
                     pass at least one as a file",
                ));
            }
        }
        if self.seed.is_some() {
            Self::require_order(
                order,
                "--seed",
                order != Method::FlowCutter,
                "minfill, mindegree, nested-dissection, merge-loop or portfolio",
            )?;
        }
        if self.steps.is_some() {
            Self::require_order(order, "--steps", order == Method::FlowCutter, "flowcutter")?;
            if self.budget.is_some() {
                return Err(usage(
                    "--steps and --budget both bound flowcutter; give one",
                ));
            }
        }
        self.validate_portfolio_only_flags(order)?;
        if let Some(hard) = self.hard_budget {
            let Some(soft) = self.budget else {
                return Err(usage("--hard-budget requires --budget"));
            };
            if hard < soft {
                return Err(usage("--hard-budget must be at least --budget"));
            }
        }
        if let Some(flag) = self
            .hedge_dims
            .is_some()
            .then_some("--hedge-dims")
            .or(self.hedge_random.is_some().then_some("--hedge-random"))
        {
            if self.hedge_dims.is_some() && self.hedge_random.is_some() {
                return Err(usage(
                    "--hedge-dims and --hedge-random each say what the hedge's weighted stages \
                     run; give one",
                ));
            }
            if self.no_hedge {
                return Err(usage(format!(
                    "{flag} asks for weighted stages and --no-hedge runs none; give one"
                )));
            }
        }
        Ok(())
    }

    fn require_order(order: Method, flag: &str, ok: bool, orders: &str) -> Result<(), CliError> {
        if !ok {
            return Err(usage(format!(
                "{flag} is not valid with --order {}; use --order {orders}",
                order.name()
            )));
        }
        Ok(())
    }

    fn validate_portfolio_only_flags(&self, order: Method) -> Result<(), CliError> {
        for (flag, given) in [
            ("--hard-budget", self.hard_budget.is_some()),
            ("--hedge-dims", self.hedge_dims.is_some()),
            ("--hedge-random", self.hedge_random.is_some()),
            ("--hedge-reserve", self.hedge_reserve.is_some()),
            ("--no-hedge", self.no_hedge),
            ("--no-bipartite-lift", self.no_bipartite_lift),
            ("--bipartite-lift-rate", self.bipartite_lift_rate.is_some()),
        ] {
            if given {
                Self::require_order(order, flag, order == Method::Portfolio, "portfolio")?;
            }
        }
        for (spec, flag) in STAGE_GATE_SPECS.iter().zip(&self.stage_gates) {
            if flag.up_to.is_some() {
                Self::require_order(
                    order,
                    spec.up_to_flag,
                    order == Method::Portfolio,
                    "portfolio",
                )?;
            }
            if flag.off {
                Self::require_order(
                    order,
                    spec.off_flag,
                    order == Method::Portfolio,
                    "portfolio",
                )?;
            }
        }
        for (flag, given) in [
            ("--capped-restarts", self.capped_restarts),
            ("--sample-band", self.sample_band.is_some()),
            ("--sample-band-alternate", self.sample_band_alternate),
            ("--sampling-patience", self.sampling_patience.is_some()),
            ("--no-sampling-patience", self.no_sampling_patience),
            (
                "--expensive-orders-up-to",
                self.expensive_orders_up_to.is_some(),
            ),
            ("--trace", self.trace),
        ] {
            if given {
                Self::require_order(order, flag, order == Method::Portfolio, "portfolio")?;
            }
        }
        Ok(())
    }

    fn validate_stage_gates_and_budgets(&self) -> Result<(), CliError> {
        self.validate_hedge_and_sampling_gates()?;
        self.validate_stage_gate_conflicts()?;
        self.validate_budget_required_stage_flags()
    }

    /// Refuse `--refine` after a portfolio that ends on its own FlowCutter
    /// candidate, which is the same cut the refinement pass looks for.
    fn validate_refine(&self, order: Method, portfolio: &PortfolioConfig) -> Result<(), CliError> {
        if self.refine && order == Method::Portfolio && portfolio.runs_flowcutter_candidate() {
            return Err(usage(
                "--refine is not valid with --order portfolio and --budget: the portfolio ends \
                 on a FlowCutter candidate of its own, so the pass would spend another --budget \
                 without narrowing the result",
            ));
        }
        Ok(())
    }

    fn validate_budget_required_stage_flags(&self) -> Result<(), CliError> {
        if self.budget.is_some() {
            return Ok(());
        }
        for (flag, given) in [
            ("--no-bipartite-lift", self.no_bipartite_lift),
            ("--bipartite-lift-rate", self.bipartite_lift_rate.is_some()),
        ] {
            if given {
                return Err(usage(format!(
                    "{flag} requires --budget: the bipartite lift runs on a share of the soft \
                     budget, and a run with no budget does not run it at all"
                )));
            }
        }
        for (spec, flag) in STAGE_GATE_SPECS.iter().zip(&self.stage_gates) {
            let Some(window) = spec.budget_window else {
                continue;
            };
            for (name, given) in [
                (spec.up_to_flag, flag.up_to.is_some()),
                (spec.off_flag, flag.off),
            ] {
                if given {
                    return Err(usage(format!(
                        "{name} requires --budget: the {} runs on a share of the {window}, and a \
                         run with no budget does not run it at all",
                        spec.stage_name
                    )));
                }
            }
        }
        Ok(())
    }

    fn validate_hedge_and_sampling_gates(&self) -> Result<(), CliError> {
        if self.hedge_reserve.is_some() {
            let stages = self
                .hedge_dims
                .as_ref()
                .map(Vec::len)
                .or(self.hedge_random)
                .unwrap_or(DEFAULT_HEDGE_DIMS.len());
            if stages < 2 {
                return Err(usage(
                    "--hedge-reserve decides how many weighted stages run after the first, and \
                     the first runs on any budget; give --hedge-dims or --hedge-random with two \
                     or more stages",
                ));
            }
            if self.no_hedge {
                return Err(usage(
                    "--hedge-reserve says how much of the budget the hedge's weighted stages may \
                     spend and --no-hedge runs none; give one",
                ));
            }
            if self.budget.is_none() {
                return Err(usage(
                    "--hedge-reserve requires --budget: the reserve is a fraction of the time the \
                     restarts would otherwise take, and a run with no budget leaves every stage \
                     unbounded",
                ));
            }
        }
        if self.bipartite_lift_rate.is_some() && self.no_bipartite_lift {
            return Err(usage(
                "--bipartite-lift-rate says how much work the bipartite lift may do, and \
                 --no-bipartite-lift turns it off",
            ));
        }
        if self.capped_restarts && self.budget.is_none() {
            return Err(usage(
                "--capped-restarts requires --budget: with no deadline the restarts stop at \
                 their count anyway",
            ));
        }
        if self.sample_band_alternate && self.sample_band == Some(0) {
            return Err(usage(
                "--sample-band-alternate alternates between the exact minimum and the band, \
                 and --sample-band 0 is the exact minimum",
            ));
        }
        if self.sampling_patience.is_some() && self.no_sampling_patience {
            return Err(usage(
                "--sampling-patience and --no-sampling-patience both say when the restarts \
                 stop; give one",
            ));
        }
        Ok(())
    }

    fn validate_stage_gate_conflicts(&self) -> Result<(), CliError> {
        for (spec, flag) in STAGE_GATE_SPECS.iter().zip(&self.stage_gates) {
            if flag.up_to.is_some() && flag.off {
                return Err(usage(format!(
                    "{} gates the {} and {} runs none; give one",
                    spec.up_to_flag, spec.stage_name, spec.off_flag
                )));
            }
        }
        Ok(())
    }

    fn build_portfolio_config(&self) -> PortfolioConfig {
        let mut config = self.budget.map_or_else(
            PortfolioConfig::standard,
            PortfolioConfig::standard_with_budget,
        );
        if let Some(hard_budget) = self.hard_budget {
            config = config.with_hard_budget(hard_budget);
        }
        if self.no_hedge {
            config = config.with_hedge(Hedge::Off);
        }
        if let Some(rate) = self.bipartite_lift_rate {
            config = config.with_bipartite_lift_rate(rate);
        }
        if self.no_bipartite_lift {
            config = config.without_bipartite_lift();
        }
        if let Some(dims) = &self.hedge_dims {
            config = config.with_hedge(Hedge::Passes(HedgeSeries::eccentricity_dims(dims)));
        }
        if let Some(stages) = self.hedge_random {
            config = config.with_hedge(Hedge::Passes(HedgeSeries::random(stages)));
        }
        if let Some(fraction) = self.hedge_reserve {
            config = config.with_hedge_reserve(fraction);
        }
        for (spec, flag) in STAGE_GATE_SPECS.iter().zip(&self.stage_gates) {
            if let Some(count) = flag.up_to {
                config = (spec.apply_up_to)(config, count);
            }
            if flag.off {
                config = (spec.apply_off)(config);
            }
        }
        if self.capped_restarts {
            config = config.with_restarts_to_deadline(false);
        }
        if let Some(band) = self.sample_band {
            config = config.with_sample_band(band);
        }
        if self.sample_band_alternate {
            config = config.with_sample_band_alternate(true);
        }
        if let Some(min_restarts) = self.sampling_patience {
            config = config.with_sampling_patience(SamplingPatience::Halving { min_restarts });
        }
        if self.no_sampling_patience {
            config = config.with_sampling_patience(SamplingPatience::Off);
        }
        if let Some(count) = self.expensive_orders_up_to {
            config = config.with_expensive_orders_up_to(count);
        }
        config
    }
}

pub(super) fn parse_args(argv: &[String]) -> Result<Args, CliError> {
    let raw = RawArgs::parse(argv)?;
    let Some(input) = raw.input.clone() else {
        return Err(usage("no input graph given"));
    };
    let order = raw.order.unwrap_or(Method::Portfolio);
    raw.validate_order_and_hedge(order)?;
    raw.validate_stage_gates_and_budgets()?;
    let portfolio = raw.build_portfolio_config();
    raw.validate_refine(order, &portfolio)?;

    Ok(Args {
        input,
        out: raw.out,
        order,
        seed: raw.seed,
        sample: raw.sample,
        weights: raw.weights,
        budget: raw.budget,
        steps: raw.steps,
        trace: raw.trace,
        refine: raw.refine,
        portfolio,
    })
}

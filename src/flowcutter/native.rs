//! Ownership, metering, and validation at the vendored C++ boundary.

use std::os::raw::c_int;
use std::ptr::NonNull;

use rustc_hash::FxHashSet;

use super::{Budget, BudgetKind, TimeoutBehavior, duration_ms};
use crate::{Error, Graph, TdBag, TreeDecomposition};

// FFI safety invariants:
//
// `NativeDecomposition::compute` is the only constructor for a foreign handle
// and rejects null before wrapping it. `Drop` frees that handle exactly once.
// Edge and readback buffers remain live for each call, and each readback buffer
// uses the size reported immediately beforehand by the same handle.
mod ffi {
    use std::os::raw::c_int;

    #[repr(C)]
    pub(super) struct TdResult {
        _private: [u8; 0],
    }

    // SAFETY: this mirrors `vendor/treedecomp/ffi.h`, which is compiled into
    // this crate. Compute calls transfer ownership of their result; readback
    // calls borrow it; `td_free` releases it.
    unsafe extern "C" {
        pub(super) fn td_compute(
            num_nodes: c_int,
            num_edges: c_int,
            edges: *const c_int,
            steps: i64,
            iterations: c_int,
            iterations_done: *mut i64,
            greedy_touches: *mut i64,
            unit_budget: i64,
            units_per_iteration: i64,
            wall_stop_ms: i64,
        ) -> *mut TdResult;
        pub(super) fn td_compute_timed_patience(
            num_nodes: c_int,
            num_edges: c_int,
            edges: *const c_int,
            steps: i64,
            iterations: c_int,
            timeout_ms: i64,
            patience_ms: i64,
            patience_unit_budget: i64,
            adapt_search: c_int,
            iterations_done: *mut i64,
            greedy_touches: *mut i64,
            unit_budget: i64,
            units_per_iteration: i64,
            wall_stop_ms: i64,
        ) -> *mut TdResult;
        pub(super) fn td_num_bags(td: *const TdResult) -> c_int;
        pub(super) fn td_bag_size(td: *const TdResult, bag_index: c_int) -> c_int;
        pub(super) fn td_bag_vertices(td: *const TdResult, bag_index: c_int, out: *mut c_int);
        pub(super) fn td_bag_num_neighbors(td: *const TdResult, bag_index: c_int) -> c_int;
        pub(super) fn td_bag_neighbors(td: *const TdResult, bag_index: c_int, out: *mut c_int);
        pub(super) fn td_free(td: *mut TdResult);
        pub(super) fn td_set_stop_flag(flag: *const u8);
    }
}

/// One owned result from the vendored backend.
struct NativeDecomposition(NonNull<ffi::TdResult>);

impl Drop for NativeDecomposition {
    fn drop(&mut self) {
        // SAFETY: the constructor accepts only a live owned handle, and this is
        // its only release point.
        unsafe { ffi::td_free(self.0.as_ptr()) };
    }
}

impl NativeDecomposition {
    /// Run the backend. `None` means it returned no decomposition or its share
    /// of a metered budget could not pay for setup.
    fn compute(num_vertices: u32, flat_edges: &[c_int], budget: Budget) -> Option<Self> {
        let num_edges = flat_edges.len() / 2;
        let vertices = u64::from(num_vertices);
        let edges = num_edges as u64;
        let elements = graph_elements(vertices, edges);

        // A timed budget is measured on the work clock while the meter is
        // armed, so converting it at that clock's rate gives the native loop
        // the same share in work units. Zero means no work-unit limit.
        let metered = crate::meter::is_armed();
        let (unit_budget, patience_unit_budget) = match budget.kind {
            BudgetKind::Timed {
                timeout, patience, ..
            } if metered => (
                duration_work_units(timeout),
                patience.map(duration_work_units).unwrap_or(0),
            ),
            _ => (0, 0),
        };

        let setup_units = SETUP_UNITS_PER_ELEMENT.saturating_mul(elements);
        if unit_budget > 0 && setup_units >= unit_budget as u64 {
            crate::meter::charge(DECLINE_UNITS_PER_ELEMENT.saturating_mul(elements));
            return None;
        }

        let search_units = (unit_budget.max(0) as u64).saturating_sub(setup_units);
        let search_budget = i64::try_from(search_units).unwrap_or(i64::MAX);
        let units_per_iteration =
            i64::try_from(iteration_work_units(vertices, edges)).unwrap_or(i64::MAX);

        // The backend tests this byte where it tests its deadline, so a caller
        // that sets the stop flag also ends a build already inside the backend.
        // SAFETY: the flag is a `static`, so the address stays valid for the
        // process; the backend only reads it.
        unsafe { ffi::td_set_stop_flag(crate::stop::flag_address()) };
        let wall_stop_ms = wall_stop_ms();

        let mut iterations_done: i64 = 0;
        let mut greedy_touches: i64 = 0;
        let raw = match budget.kind {
            BudgetKind::Timed {
                timeout,
                patience,
                iterations,
                steps,
                timeout_behavior,
            } => {
                let timeout_ms = duration_ms(timeout);
                let patience_ms = patience.map(duration_ms).unwrap_or(0);
                let (steps, iterations) = ffi_step_limits(steps, iterations);
                let steps = match timeout_behavior {
                    TimeoutBehavior::AdaptSearch => steps,
                    TimeoutBehavior::StopOnly => scaled_steps(steps, num_edges),
                };
                // SAFETY: all input and output buffers remain live for the
                // call; a non-null returned handle transfers ownership.
                unsafe {
                    ffi::td_compute_timed_patience(
                        num_vertices as c_int,
                        num_edges as c_int,
                        flat_edges.as_ptr(),
                        steps,
                        iterations,
                        timeout_ms,
                        patience_ms,
                        patience_unit_budget,
                        timeout_behavior.as_ffi(),
                        &raw mut iterations_done,
                        &raw mut greedy_touches,
                        search_budget,
                        units_per_iteration,
                        wall_stop_ms,
                    )
                }
            }
            BudgetKind::Steps { steps, iterations } => {
                let (steps, iterations) = ffi_step_limits(steps, iterations);
                // SAFETY: as for the timed call above.
                unsafe {
                    ffi::td_compute(
                        num_vertices as c_int,
                        num_edges as c_int,
                        flat_edges.as_ptr(),
                        scaled_steps(steps, num_edges),
                        iterations,
                        &raw mut iterations_done,
                        &raw mut greedy_touches,
                        search_budget,
                        units_per_iteration,
                        wall_stop_ms,
                    )
                }
            }
        };

        // Wrap a live handle before charging so a panic cannot leak `raw`;
        // `NonNull::new` rejects null without constructing `Self`.
        let handle = NonNull::new(raw).map(Self);
        charge_build(vertices, edges, iterations_done, greedy_touches);
        handle
    }
}

fn ffi_step_limits(steps: u64, iterations: u32) -> (i64, i32) {
    let steps = i64::try_from(steps).expect("public FlowCutter validation bounds steps");
    let iterations =
        i32::try_from(iterations).expect("public FlowCutter validation bounds iterations");
    (steps, iterations)
}

/// The wall cutoff in force ([`crate::deadline::WallGuard`]) as the backend's
/// `wall_stop_ms`, which holds whether or not the build is metered. Zero means
/// no cutoff, so one that has already passed asks for the earliest stop: the
/// backend's first decomposition.
fn wall_stop_ms() -> i64 {
    crate::deadline::wall_cutoff().map_or(0, |end| {
        let left = end.saturating_duration_since(std::time::Instant::now());
        i64::try_from(left.as_millis()).unwrap_or(i64::MAX).max(1)
    })
}

fn duration_work_units(duration: std::time::Duration) -> i64 {
    let milliseconds = duration_ms(duration) as u64;
    let units = milliseconds.saturating_mul(crate::meter::UNITS_PER_MS);
    i64::try_from(units).unwrap_or(i64::MAX)
}

/// Run the native backend and validate everything copied across the boundary.
pub(super) fn run(graph: &Graph, budget: Budget) -> Result<TreeDecomposition, Error> {
    let mut flat_edges = Vec::with_capacity(graph.edges.len() * 2);
    for &(left, right) in &graph.edges {
        flat_edges.push(left as c_int);
        flat_edges.push(right as c_int);
    }

    let native = NativeDecomposition::compute(graph.num_vertices, &flat_edges, budget)
        .ok_or(Error::NoDecomposition)?;
    extract(&native, graph)
}

/// Copy a result without normalizing it first, then validate the copied value.
/// Keeping the backend's adjacency intact lets validation detect asymmetric,
/// repeated, or cyclic bag edges instead of accidentally repairing them.
fn extract(native: &NativeDecomposition, graph: &Graph) -> Result<TreeDecomposition, Error> {
    // SAFETY: `native` owns a live handle. Each probe-then-fill pair uses that
    // same immutable handle and a buffer of the reported size.
    unsafe {
        let num_bags = ffi::td_num_bags(native.0.as_ptr());
        if num_bags == 0 {
            return Err(Error::NoDecomposition);
        }
        if num_bags < 0 {
            return Err(Error::InvalidDecomposition(
                "FlowCutter returned a negative bag count".into(),
            ));
        }
        let num_bags = num_bags as usize;
        let mut bags = Vec::with_capacity(num_bags);
        let mut adjacency = Vec::with_capacity(num_bags);

        for bag_index in 0..num_bags {
            let bag_size = ffi::td_bag_size(native.0.as_ptr(), bag_index as c_int);
            let vertices: Vec<u32> = read_bag_items(
                bag_index,
                bag_size,
                graph.num_vertices as usize,
                "size",
                "vertex",
                |out| ffi::td_bag_vertices(native.0.as_ptr(), bag_index as c_int, out),
            )?;
            bags.push(TdBag::from_algorithm_order(vertices));

            let neighbor_count = ffi::td_bag_num_neighbors(native.0.as_ptr(), bag_index as c_int);
            let neighbors: Vec<usize> = read_bag_items(
                bag_index,
                neighbor_count,
                num_bags,
                "neighbor count",
                "neighbor",
                |out| ffi::td_bag_neighbors(native.0.as_ptr(), bag_index as c_int, out),
            )?;
            adjacency.push(neighbors);
        }

        let adjacency = reconstruct_native_adjacency(&adjacency)?;
        let decomposition = TreeDecomposition::from_parts(graph.num_vertices, bags, adjacency);
        decomposition.validate(graph)?;
        Ok(decomposition)
    }
}

pub(super) fn read_bag_items<T: TryFrom<usize>>(
    bag_index: usize,
    count: c_int,
    limit: usize,
    count_what: &str,
    item_what: &str,
    fill: impl FnOnce(*mut c_int),
) -> Result<Vec<T>, Error> {
    if count < 0 || count as usize > limit {
        return Err(Error::InvalidDecomposition(format!(
            "FlowCutter bag {bag_index} has invalid {count_what} {count}"
        )));
    }
    let mut raw = vec![0; count as usize];
    fill(raw.as_mut_ptr());
    raw.into_iter()
        .map(|item| {
            usize::try_from(item)
                .ok()
                .filter(|&index| index < limit)
                .and_then(|index| T::try_from(index).ok())
                .ok_or_else(|| {
                    Error::InvalidDecomposition(format!(
                        "FlowCutter bag {bag_index} contains invalid {item_what} {item}"
                    ))
                })
        })
        .collect()
}

/// Validate the raw backend bag adjacency and rebuild it in the native
/// adapter's stable orientation: edges are admitted when their lower-index
/// endpoint is visited. Lower neighbours therefore precede a bag's forward
/// neighbours, while the decomposer's meaningful forward-neighbour order is
/// retained.
pub(super) fn reconstruct_native_adjacency(
    native: &[Vec<usize>],
) -> Result<Vec<Vec<usize>>, Error> {
    let num_bags = native.len();
    let mut arcs =
        FxHashSet::with_capacity_and_hasher(num_bags.saturating_mul(2), Default::default());
    let mut adjacency = vec![Vec::new(); num_bags];
    for (bag, neighbours) in native.iter().enumerate() {
        for &neighbour in neighbours {
            if neighbour >= num_bags {
                return Err(Error::InvalidDecomposition(format!(
                    "FlowCutter bag {bag} has neighbour {neighbour}, outside 0..{num_bags}"
                )));
            }
            if neighbour == bag {
                return Err(Error::InvalidDecomposition(format!(
                    "FlowCutter bag {bag} is adjacent to itself"
                )));
            }
            if !arcs.insert((bag, neighbour)) {
                return Err(Error::InvalidDecomposition(format!(
                    "FlowCutter bag {neighbour} occurs more than once in adjacency list {bag}"
                )));
            }
            if neighbour > bag {
                adjacency[bag].push(neighbour);
                adjacency[neighbour].push(bag);
            }
        }
    }
    for (bag, neighbours) in native.iter().enumerate() {
        for &neighbour in neighbours {
            if !arcs.contains(&(neighbour, bag)) {
                return Err(Error::InvalidDecomposition(format!(
                    "FlowCutter bag {bag} names {neighbour} as a neighbour, but the reverse edge is missing"
                )));
            }
        }
    }
    Ok(adjacency)
}

/// Fitted setup charge per vertex or directed edge touched by the backend.
const SETUP_UNITS_PER_ELEMENT: u64 = 6_000;
/// Fitted charge per arc and square root of the vertex count for one restart.
const ITERATION_UNITS_PER_FLOW: u64 = 50;
/// Cost of constructing the edge buffer when a metered build is declined.
const DECLINE_UNITS_PER_ELEMENT: u64 = 20;

fn graph_elements(vertices: u64, edges: u64) -> u64 {
    vertices.saturating_add(edges.saturating_mul(2))
}

/// Work charged for one FlowCutter restart on this graph.
pub(crate) fn iteration_work_units(vertices: u64, edges: u64) -> u64 {
    ITERATION_UNITS_PER_FLOW
        .saturating_mul(edges.saturating_mul(2))
        .saturating_mul(vertices.isqrt())
}

/// Work the backend does before it first looks at its deadline: the setup pass
/// plus one restart. The timed loop tests the clock between restarts, so a
/// window shorter than this cannot stop the run inside it.
pub(crate) fn first_restart_units(vertices: u64, edges: u64) -> u64 {
    SETUP_UNITS_PER_ELEMENT
        .saturating_mul(graph_elements(vertices, edges))
        .saturating_add(iteration_work_units(vertices, edges))
}

/// Charge the vendored backend's work to the meter.
///
/// Metered runs only, unlike [`crate::meter::charge`], which counts either
/// way so that a loop can pace its clock reads by the work it has done: one
/// call into the backend is one uninterruptible search with no such loop
/// inside it, so an unarmed run has nothing to pace.
fn charge_build(vertices: u64, edges: u64, iterations_done: i64, greedy_touches: i64) {
    if !crate::meter::is_armed() {
        return;
    }
    let setup = SETUP_UNITS_PER_ELEMENT.saturating_mul(graph_elements(vertices, edges));
    let search =
        (iterations_done.max(0) as u64).saturating_mul(iteration_work_units(vertices, edges));
    crate::meter::charge(
        setup
            .saturating_add(search)
            .saturating_add(greedy_touches.max(0) as u64),
    );
}

/// Clamp the backend's step ceiling to the amount small graphs can use.
fn scaled_steps(steps: i64, num_edges: usize) -> i64 {
    steps.min(10_000i64.max(50 * num_edges as i64))
}

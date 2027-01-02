//! Exact IEEE-754 side-weight bounds, FM balance windows, tiny/index fallbacks,
//! and post-uncoarsening partition repair shared by graph and hypergraph
//! bisectors.

use crate::Error;

/// Check the balance tolerance shared by both public bisectors.
pub(in crate::partition) fn validate_max_imbalance(value: f64, kind: &str) -> Result<(), Error> {
    if !value.is_finite() || !(0.0..=0.5).contains(&value) {
        return Err(Error::InvalidInput(format!(
            "{kind} imbalance must be in 0.0..=0.5, got {value}"
        )));
    }
    Ok(())
}

/// The bisection of `n` vertices by index: the first half to side 0, the rest
/// to side 1.
///
/// The answer both bisectors fall back on when the partitioner has nothing to
/// work with — no edges at all, or a pass that put every vertex on one side.
/// Neither is a partition a caller can recurse into, and a caller that asked
/// for a bisection has to get two non-empty sides for any `n >= 2`.
pub(in crate::partition) fn index_split(n: usize) -> Vec<u8> {
    let mut part = vec![0u8; n];
    part[n / 2..].fill(1);
    part
}

/// The bisection of `n` vertices that needs no partitioner at all, for the
/// three sizes where there is only one answer; `None` once there is a choice
/// to make.
pub(in crate::partition) fn tiny_bisection(n: usize) -> Option<Vec<u8>> {
    match n {
        0 => Some(Vec::new()),
        1 => Some(vec![0]),
        2 => Some(vec![0, 1]),
        _ => None,
    }
}

/// `ceil((0.5 + max_imbalance) * total)`, the most either side of a bisection
/// may hold, for `max_imbalance` in `0.0..=0.5`.
///
/// Evaluated in exact integer arithmetic at the lower boundary of
/// `max_imbalance`'s IEEE-754 round-to-nearest-even interval, so any real
/// imbalance `r` (decimal such as `0.05` or rational such as `1/6`, `2/7`,
/// `1/15`, `1/11`) that rounds to `max_imbalance` never produces a bound above
/// `ceil((0.5 + r) * total)`.
pub(in crate::partition) fn max_side_weight(total: u64, max_imbalance: f64) -> u64 {
    if total == 0 {
        return 0;
    }
    if max_imbalance <= 0.0 {
        return total.div_ceil(2);
    }
    if max_imbalance >= 0.5 {
        return total;
    }

    // Lower midpoint `p / 2^k` of `max_imbalance`'s IEEE-754 rounding interval
    // (`1 <= p < 2^55`, `55 <= k <= 1075`). Under round-to-nearest-even, an odd
    // trailing bit excludes the midpoint (`r > p / 2^k`); an even bit includes
    // it (`r >= p / 2^k`).
    let bits = max_imbalance.to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as u32;
    let frac = bits & ((1u64 << 52) - 1);
    let (p, k) = if exp_bits == 0 {
        (2 * frac - 1, 1075)
    } else if frac == 0 && exp_bits > 1 {
        ((1u64 << 54) - 1, 1077 - exp_bits)
    } else {
        let mantissa = (1u64 << 52) | frac;
        (2 * mantissa - 1, 1076 - exp_bits)
    };

    let half = total / 2;
    // For `k >= 120`, `total * p < 2^64 * 2^55 = 2^119 < 2^(k - 1)`, so
    // `0 < total * (p / 2^k) < 0.5` and `total * (0.5 + p / 2^k)` lies
    // strictly inside `(half, half + 1)` whether `total` is even or odd.
    if k >= 120 {
        return half + 1;
    }

    let prod = u128::from(total) * u128::from(p);
    let num = prod + (u128::from(total & 1) << (k - 1));
    let extra = if bits & 1 == 1 {
        (num >> k) + 1
    } else {
        let denom = 1u128 << k;
        (num + denom - 1) >> k
    };
    half + extra as u64
}

/// Enforce the public bisection contract after uncoarsening. At the finest
/// level every vertex has unit weight, so moving the last assignments from an
/// oversized side repairs the count while changing as few vertices as
/// possible. For two or more vertices, each side retains at least one.
pub(in crate::partition) fn repair_bisection(mut part: Vec<u8>, max_imbalance: f64) -> Vec<u8> {
    let num_vertices = part.len();
    if num_vertices < 2 {
        return part;
    }

    let max_side_size =
        (max_side_weight(num_vertices as u64, max_imbalance) as usize).min(num_vertices - 1);
    let side_zero_size = part.iter().filter(|&&side| side == 0).count();
    if side_zero_size > max_side_size {
        let mut to_move = side_zero_size - max_side_size;
        for side in part.iter_mut().rev() {
            if *side == 0 && to_move > 0 {
                *side = 1;
                to_move -= 1;
            }
        }
    } else if num_vertices - side_zero_size > max_side_size {
        let mut to_move = num_vertices - side_zero_size - max_side_size;
        for side in part.iter_mut().rev() {
            if *side == 1 && to_move > 0 {
                *side = 0;
                to_move -= 1;
            }
        }
    }
    part
}

/// The weight window either side of a bisection has to stay in under
/// `max_imbalance`, as `(min, max)`.
///
/// One bound, applied to both sides: whatever `max_imbalance` allows the heavy
/// side is denied to the light one. Weights are in fine-vertex units, so at coarse
/// levels a single vertex can be too heavy to move anywhere.
pub(in crate::partition) fn balance_bounds(
    vertex_weights: &[u32],
    max_imbalance: f64,
) -> (u32, u32) {
    let total_weight: u32 = vertex_weights.iter().sum();
    let max_part_weight = max_side_weight(u64::from(total_weight), max_imbalance) as u32;
    let min_part_weight = total_weight.saturating_sub(max_part_weight);
    (min_part_weight, max_part_weight)
}

/// The balance a Fiduccia-Mattheyses pass starts from: the weight already on
/// each side of the partition, and the window a move has to leave both sides
/// inside.
pub(in crate::partition) struct FmBalance {
    /// Total vertex weight on each side.
    pub(in crate::partition) weight: [u32; 2],
    /// The lightest a side may become.
    pub(in crate::partition) min_part_weight: u32,
    /// The heaviest a side may become.
    pub(in crate::partition) max_part_weight: u32,
}

/// Weigh `part` and read off the balance window, or `None` when there is
/// nothing for a pass to do — with two vertices or fewer, moving one cannot
/// improve a cut without emptying a side.
///
/// `n` is the vertex count of the graph `part` partitions; `vertex_weights` is that
/// graph's vertex weights.
pub(in crate::partition) fn fm_balance(
    n: usize,
    vertex_weights: &[u32],
    part: &[u8],
    max_imbalance: f64,
) -> Option<FmBalance> {
    if n <= 2 {
        return None;
    }
    let (min_part_weight, max_part_weight) = balance_bounds(vertex_weights, max_imbalance);
    let mut weight = [0u32; 2];
    for v in 0..n {
        weight[part[v] as usize] += vertex_weights[v];
    }
    Some(FmBalance {
        weight,
        min_part_weight,
        max_part_weight,
    })
}

//! Greedy min-fill and min-degree elimination cores.
//!
//! The deterministic cores use a seeded salt after their algorithmic keys.
//! The sampling cores draw from the full set tied on the primary key.

mod bucket_map;
mod degree_queue;
mod deterministic;
mod fill_affected;
mod fill_count;
mod min_degree;
mod min_fill;
mod sampling;

#[cfg(test)]
mod tests;

pub(super) use fill_count::{FillScratch, initial_fill};
pub(super) use min_degree::eliminate_min_degree;
pub(super) use min_fill::{FillOptions, eliminate_min_fill, eliminate_min_fill_with};
pub(super) use sampling::{
    SampleDraw, SampleScratch, SampleSeed, eliminate_sampled_fill_degree,
    eliminate_sampled_min_degree, eliminate_sampled_min_fill, eliminate_sampled_relative_fill,
};

/// Above this many active vertices, a single cheap-mode eliminate on a dense
/// residual can overshoot the deadline by seconds. Emergency-bail immediately
/// on deadline rather than attempting cheap-mode elimination at this scale.
const CHEAP_MODE_MAX_ACTIVE: usize = 512;

/// What every elimination heap entry can be asked, whatever its ordering key:
/// which vertex it stands for, and the score it recorded when it was pushed.
trait ElimEntry {
    fn vertex(&self) -> u32;
    /// The fill or degree at push time. The skeleton compares it against a
    /// fresh measurement to spot an entry whose ordering key no longer holds.
    fn snapshot(&self) -> u64;
}
